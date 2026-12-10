//! Szybki silnik prostokątnego rozkroju 2D dla Nanxing Converter:
//! - `MaxRects` (`Prostokąty`) — wieloheurystyczne pakowanie maksymalizujące upakowanie i duże resztki,
//! - `GuillotineX` (`Gilotyna`) — cięcia gilotynowe na wskroś z preferencją cięcia po osi **X** (pasy poziome).
//!
//! Obsługuje usłojenie (`GrainDirection`), `Margines` (`trim_mm`), `Frez/Luz` (`kerf_mm`),
//! zamrożone formatki jako przeszkody oraz arkusze/resztki z zakładki `Arkusze`.

use std::collections::HashMap;

use crate::dxf_reader::poly_bbox;
use crate::model::GrainDirection;
use crate::nesting::{
    NestConfig, NestEngineMode, NestInputPart, NestRotationMode, NestedPartInstance, NestedSheet,
    polygon_visual_center, transform_pt,
};
use crate::stock_sheets::StockSheetEntry;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FreeRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, Copy)]
struct RectItemSpec {
    length: f64,
    width: f64,
    allow_0: bool,
    allow_90: bool,
    area: f64,
}

#[derive(Debug, Clone, Copy)]
struct PlacedRectItem {
    part_idx: usize,
    /// Pozycja lewego dolnego rogu w przestrzeni użytkowej `[0..usable_w, 0..usable_h]` (bez kerfu).
    x: f64,
    y: f64,
    /// Wymiar po ewentualnym obrocie (bez kerfu).
    w: f64,
    h: f64,
    rotated_90: bool,
}

#[derive(Debug, Clone, Copy)]
enum SortOrder {
    AreaDesc,
    MaxSideDesc,
    ShortSideDesc,
    WidthDesc,
    HeightDesc,
    PerimeterDesc,
}

#[derive(Debug, Clone, Copy)]
enum MaxRectsRule {
    BestShortSideFit,
    BestLongSideFit,
    BestAreaFit,
    BottomLeft,
}

#[derive(Debug, Clone, Copy)]
enum GuillotineRule {
    BestShortAxisFit,
    BestAreaFit,
    BottomLeftX,
}

const EPS: f64 = 1e-4;

fn allowed_orientations(part: &NestInputPart, rot_mode: NestRotationMode) -> (bool, bool) {
    if let Some(allow_90) = part.rotation_90_override {
        return if allow_90 {
            (true, true)
        } else {
            match part.grain {
                GrainDirection::Width => (false, true),
                _ => (true, false),
            }
        };
    }
    match rot_mode {
        NestRotationMode::RespectGrain => match part.grain {
            GrainDirection::Length => (true, false),
            GrainDirection::Width => (false, true),
            GrainDirection::None => (true, true),
        },
        NestRotationMode::Step90 | NestRotationMode::Step5 | NestRotationMode::Continuous => {
            (true, true)
        }
    }
}

/// Wybiera listę indeksów z `items`, które najlepiej mieszczą się na jednej płycie
/// o wymiarach `(sheet_length, sheet_width)` z zachowaniem `trim_mm`, `kerf_mm`
/// oraz opcjonalnych przeszkód (zamrożonych formatek w układzie płyty `[0..sheet_length]`).
fn pack_best_single_bin(
    items: &[RectItemSpec],
    sheet_length: f64,
    sheet_width: f64,
    trim_mm: f64,
    kerf_mm: f64,
    obstacles_sheet_coords: &[[f64; 4]],
    engine: NestEngineMode,
) -> Vec<PlacedRectItem> {
    let trim = trim_mm.max(0.0);
    let kerf = kerf_mm.max(0.0);
    let usable_w = sheet_length - 2.0 * trim;
    let usable_h = sheet_width - 2.0 * trim;
    if usable_w <= 1.0 || usable_h <= 1.0 || items.is_empty() {
        return Vec::new();
    }

    // Przestrzeń kontenera powiększona o `kerf` na prawym/górnym końcu tak,
    // aby każda formatka o rozmiarze `(w + kerf, h + kerf)` mogła dotknąć prawej/górnej krawędzi `usable`.
    let bin_w = usable_w + kerf;
    let bin_h = usable_h + kerf;

    let mut obs_bin: Vec<FreeRect> = Vec::with_capacity(obstacles_sheet_coords.len());
    for o in obstacles_sheet_coords {
        let ox0 = (o[0] - trim).max(0.0);
        let oy0 = (o[1] - trim).max(0.0);
        let ox1 = (o[2] - trim + kerf).min(bin_w);
        let oy1 = (o[3] - trim + kerf).min(bin_h);
        if ox1 > ox0 + EPS && oy1 > oy0 + EPS {
            obs_bin.push(FreeRect {
                x: ox0,
                y: oy0,
                w: ox1 - ox0,
                h: oy1 - oy0,
            });
        }
    }

    let orders = [
        SortOrder::AreaDesc,
        SortOrder::MaxSideDesc,
        SortOrder::ShortSideDesc,
        SortOrder::WidthDesc,
        SortOrder::HeightDesc,
        SortOrder::PerimeterDesc,
    ];

    let mut best: Vec<PlacedRectItem> = Vec::new();
    let mut best_score = (-1.0_f64, 0usize, f64::NEG_INFINITY);

    for &ord in &orders {
        let mut indices: Vec<usize> = (0..items.len()).collect();
        sort_item_indices(&mut indices, items, ord);

        match engine {
            NestEngineMode::GuillotineX => {
                for rule in [
                    GuillotineRule::BottomLeftX,
                    GuillotineRule::BestShortAxisFit,
                    GuillotineRule::BestAreaFit,
                ] {
                    let cand = run_guillotine_x(&indices, items, bin_w, bin_h, kerf, &obs_bin, rule);
                    evaluate_candidate(&cand, items, &mut best, &mut best_score);
                }
                if obs_bin.is_empty() {
                    let cand = run_shelf_x(&indices, items, bin_w, bin_h, kerf);
                    evaluate_candidate(&cand, items, &mut best, &mut best_score);
                }
            }
            NestEngineMode::GuillotineY => {
                for rule in [
                    GuillotineRule::BottomLeftX,
                    GuillotineRule::BestShortAxisFit,
                    GuillotineRule::BestAreaFit,
                ] {
                    let cand = run_guillotine_y(&indices, items, bin_w, bin_h, kerf, &obs_bin, rule);
                    evaluate_candidate(&cand, items, &mut best, &mut best_score);
                }
                if obs_bin.is_empty() {
                    let cand = run_shelf_y(&indices, items, bin_w, bin_h, kerf);
                    evaluate_candidate(&cand, items, &mut best, &mut best_score);
                }
            }
            _ => {
                for rule in [
                    MaxRectsRule::BestShortSideFit,
                    MaxRectsRule::BestLongSideFit,
                    MaxRectsRule::BestAreaFit,
                    MaxRectsRule::BottomLeft,
                ] {
                    let cand = run_maxrects(&indices, items, bin_w, bin_h, kerf, &obs_bin, rule);
                    evaluate_candidate(&cand, items, &mut best, &mut best_score);
                }
            }
        }
    }

    best
}

fn evaluate_candidate(
    cand: &[PlacedRectItem],
    items: &[RectItemSpec],
    best: &mut Vec<PlacedRectItem>,
    best_score: &mut (f64, usize, f64),
) {
    let area: f64 = cand.iter().map(|p| items[p.part_idx].area).sum();
    let count = cand.len();
    // Tie-breaker: im mniejsza obwiednia zajęta w narożniku (preferuj zwarty układ przy (0,0)), tym większa resztka!
    let max_x = cand.iter().map(|p| p.x + p.w).fold(0.0_f64, f64::max);
    let max_y = cand.iter().map(|p| p.y + p.h).fold(0.0_f64, f64::max);
    let compactness = -(max_x * max_y);
    let score = (area, count, compactness);
    if score.0 > best_score.0 + 1.0
        || ((score.0 - best_score.0).abs() <= 1.0
            && (score.1 > best_score.1 || (score.1 == best_score.1 && score.2 > best_score.2)))
    {
        *best_score = score;
        *best = cand.to_vec();
    }
}

fn sort_item_indices(indices: &mut [usize], items: &[RectItemSpec], ord: SortOrder) {
    indices.sort_by(|&a, &b| {
        let ia = &items[a];
        let ib = &items[b];
        match ord {
            SortOrder::AreaDesc => ib.area.total_cmp(&ia.area),
            SortOrder::MaxSideDesc => ib.length.max(ib.width).total_cmp(&ia.length.max(ia.width)),
            SortOrder::ShortSideDesc => ib.length.min(ib.width).total_cmp(&ia.length.min(ia.width)),
            SortOrder::WidthDesc => ib.length.total_cmp(&ia.length).then_with(|| ib.width.total_cmp(&ia.width)),
            SortOrder::HeightDesc => ib.width.total_cmp(&ia.width).then_with(|| ib.length.total_cmp(&ia.length)),
            SortOrder::PerimeterDesc => (ib.length + ib.width).total_cmp(&(ia.length + ia.width)),
        }
    });
}

fn init_free_rects(bin_w: f64, bin_h: f64, obs_bin: &[FreeRect]) -> Vec<FreeRect> {
    let mut free = vec![FreeRect {
        x: 0.0,
        y: 0.0,
        w: bin_w,
        h: bin_h,
    }];
    for &obs in obs_bin {
        let mut next = Vec::with_capacity(free.len() * 2);
        for fr in free {
            split_free_rect_by_box(fr, obs, &mut next);
        }
        prune_free_rects(&mut next);
        free = next;
    }
    free
}

fn split_free_rect_by_box(fr: FreeRect, used: FreeRect, out: &mut Vec<FreeRect>) {
    if used.x >= fr.x + fr.w - EPS
        || used.x + used.w <= fr.x + EPS
        || used.y >= fr.y + fr.h - EPS
        || used.y + used.h <= fr.y + EPS
    {
        out.push(fr);
        return;
    }

    if used.x > fr.x + EPS {
        out.push(FreeRect {
            x: fr.x,
            y: fr.y,
            w: used.x - fr.x,
            h: fr.h,
        });
    }
    if used.x + used.w < fr.x + fr.w - EPS {
        out.push(FreeRect {
            x: used.x + used.w,
            y: fr.y,
            w: (fr.x + fr.w) - (used.x + used.w),
            h: fr.h,
        });
    }
    if used.y > fr.y + EPS {
        out.push(FreeRect {
            x: fr.x,
            y: fr.y,
            w: fr.w,
            h: used.y - fr.y,
        });
    }
    if used.y + used.h < fr.y + fr.h - EPS {
        out.push(FreeRect {
            x: fr.x,
            y: used.y + used.h,
            w: fr.w,
            h: (fr.y + fr.h) - (used.y + used.h),
        });
    }
}

fn prune_free_rects(free: &mut Vec<FreeRect>) {
    free.retain(|r| r.w > 1.0 && r.h > 1.0);
    let mut i = 0;
    while i < free.len() {
        let mut j = i + 1;
        let mut remove_i = false;
        while j < free.len() {
            if is_contained_in(free[i], free[j]) {
                remove_i = true;
                break;
            }
            if is_contained_in(free[j], free[i]) {
                free.swap_remove(j);
                continue;
            }
            j += 1;
        }
        if remove_i {
            free.swap_remove(i);
        } else {
            i += 1;
        }
    }
}

#[inline]
fn is_contained_in(a: FreeRect, b: FreeRect) -> bool {
    a.x >= b.x - EPS
        && a.y >= b.y - EPS
        && a.x + a.w <= b.x + b.w + EPS
        && a.y + a.h <= b.y + b.h + EPS
}

fn run_maxrects(
    order: &[usize],
    items: &[RectItemSpec],
    bin_w: f64,
    bin_h: f64,
    kerf: f64,
    obs_bin: &[FreeRect],
    rule: MaxRectsRule,
) -> Vec<PlacedRectItem> {
    let mut free = init_free_rects(bin_w, bin_h, obs_bin);
    let mut placed = Vec::with_capacity(order.len());

    for &idx in order {
        let it = &items[idx];
        let mut best_pos: Option<(f64, f64, f64, f64, bool, (f64, f64))> = None;

        for &fr in &free {
            let candidates = [
                (it.allow_0, it.length, it.width, false),
                (
                    it.allow_90 && (!it.allow_0 || (it.length - it.width).abs() > 1e-3),
                    it.width,
                    it.length,
                    true,
                ),
            ];
            for (allowed, rw, rh, rot90) in candidates {
                if !allowed {
                    continue;
                }
                let bw = rw + kerf;
                let bh = rh + kerf;
                if bw <= fr.w + EPS && bh <= fr.h + EPS {
                    let rem_x = (fr.w - bw).max(0.0);
                    let rem_y = (fr.h - bh).max(0.0);
                    let score = match rule {
                        MaxRectsRule::BestShortSideFit => (rem_x.min(rem_y), rem_x.max(rem_y)),
                        MaxRectsRule::BestLongSideFit => (rem_x.max(rem_y), rem_x.min(rem_y)),
                        MaxRectsRule::BestAreaFit => {
                            ((fr.w * fr.h - bw * bh).max(0.0), rem_x.min(rem_y))
                        }
                        MaxRectsRule::BottomLeft => (fr.y, fr.x),
                    };
                    let take = match best_pos {
                        None => true,
                        Some((_, _, _, _, _, bs)) => {
                            score.0 < bs.0 - EPS
                                || ((score.0 - bs.0).abs() <= EPS && score.1 < bs.1 - EPS)
                        }
                    };
                    if take {
                        best_pos = Some((fr.x, fr.y, rw, rh, rot90, score));
                    }
                }
            }
        }

        if let Some((px, py, rw, rh, rot90, _)) = best_pos {
            let used = FreeRect {
                x: px,
                y: py,
                w: rw + kerf,
                h: rh + kerf,
            };
            let mut next_free = Vec::with_capacity(free.len() + 8);
            for fr in free {
                split_free_rect_by_box(fr, used, &mut next_free);
            }
            prune_free_rects(&mut next_free);
            free = next_free;

            placed.push(PlacedRectItem {
                part_idx: idx,
                x: px,
                y: py,
                w: rw,
                h: rh,
                rotated_90: rot90,
            });
        }
    }

    placed
}

/// Gilotyna preferująca pełne cięcia wzdłuż osi **X** (`SplitHorizontalFirst`):
/// po wstawieniu formatki o wysokości `bh` najpierw odcina górny pas o pełnej szerokości `fr.w`,
/// a resztę po prawej stronie zostawia o wysokości `bh`.
fn run_guillotine_x(
    order: &[usize],
    items: &[RectItemSpec],
    bin_w: f64,
    bin_h: f64,
    kerf: f64,
    obs_bin: &[FreeRect],
    rule: GuillotineRule,
) -> Vec<PlacedRectItem> {
    let mut free = init_free_rects(bin_w, bin_h, obs_bin);
    let mut placed = Vec::with_capacity(order.len());

    for &idx in order {
        let it = &items[idx];
        let mut best_choice: Option<(usize, f64, f64, bool, (f64, f64))> = None;

        for (fi, &fr) in free.iter().enumerate() {
            let candidates = [
                (it.allow_0, it.length, it.width, false),
                (
                    it.allow_90 && (!it.allow_0 || (it.length - it.width).abs() > 1e-3),
                    it.width,
                    it.length,
                    true,
                ),
            ];
            for (allowed, rw, rh, rot90) in candidates {
                if !allowed {
                    continue;
                }
                let bw = rw + kerf;
                let bh = rh + kerf;
                if bw <= fr.w + EPS && bh <= fr.h + EPS {
                    let rem_x = (fr.w - bw).max(0.0);
                    let rem_y = (fr.h - bh).max(0.0);
                    let score = match rule {
                        GuillotineRule::BottomLeftX => (fr.y, fr.x),
                        GuillotineRule::BestShortAxisFit => (rem_y, rem_x),
                        GuillotineRule::BestAreaFit => ((fr.w * fr.h - bw * bh).max(0.0), fr.y),
                    };
                    let take = match best_choice {
                        None => true,
                        Some((_, _, _, _, bs)) => {
                            score.0 < bs.0 - EPS
                                || ((score.0 - bs.0).abs() <= EPS && score.1 < bs.1 - EPS)
                        }
                    };
                    if take {
                        best_choice = Some((fi, rw, rh, rot90, score));
                    }
                }
            }
        }

        if let Some((fi, rw, rh, rot90, _)) = best_choice {
            let fr = free.swap_remove(fi);
            let bw = rw + kerf;
            let bh = rh + kerf;

            // Preferencja cięcia po X (linia pozioma przez całą szerokość `fr.w`):
            // 1) Górny pas na całą szerokość `fr.w`
            if fr.h - bh > 1.0 {
                free.push(FreeRect {
                    x: fr.x,
                    y: fr.y + bh,
                    w: fr.w,
                    h: fr.h - bh,
                });
            }
            // 2) Prawy prostokąt w tym samym pasie `bh`
            if fr.w - bw > 1.0 {
                free.push(FreeRect {
                    x: fr.x + bw,
                    y: fr.y,
                    w: fr.w - bw,
                    h: bh,
                });
            }

            placed.push(PlacedRectItem {
                part_idx: idx,
                x: fr.x,
                y: fr.y,
                w: rw,
                h: rh,
                rotated_90: rot90,
            });
        }
    }

    placed
}

/// Półkowy układacz wzdłuż osi X (pełne cięcia gilotynowe na X dla każdego pasa).
fn run_shelf_x(
    order: &[usize],
    items: &[RectItemSpec],
    bin_w: f64,
    bin_h: f64,
    kerf: f64,
) -> Vec<PlacedRectItem> {
    struct Shelf {
        y: f64,
        h: f64,
        used_w: f64,
    }
    let mut shelves: Vec<Shelf> = Vec::new();
    let mut next_y = 0.0_f64;
    let mut placed = Vec::with_capacity(order.len());

    for &idx in order {
        let it = &items[idx];
        let candidates = [
            (it.allow_0, it.length, it.width, false),
            (
                it.allow_90 && (!it.allow_0 || (it.length - it.width).abs() > 1e-3),
                it.width,
                it.length,
                true,
            ),
        ];

        // Najpierw spróbuj w istniejącym pasie poziomym (o najmniejszym luzie wysokości)
        let mut best_shelf: Option<(usize, f64, f64, bool, f64)> = None;
        for (si, sh) in shelves.iter().enumerate() {
            for &(allowed, rw, rh, rot90) in &candidates {
                if !allowed {
                    continue;
                }
                let bw = rw + kerf;
                let bh = rh + kerf;
                if sh.used_w + bw <= bin_w + EPS && bh <= sh.h + EPS {
                    let waste_h = sh.h - bh;
                    if best_shelf.is_none_or(|b| waste_h < b.4) {
                        best_shelf = Some((si, rw, rh, rot90, waste_h));
                    }
                }
            }
        }

        if let Some((si, rw, rh, rot90, _)) = best_shelf {
            let sh = &mut shelves[si];
            placed.push(PlacedRectItem {
                part_idx: idx,
                x: sh.used_w,
                y: sh.y,
                w: rw,
                h: rh,
                rotated_90: rot90,
            });
            sh.used_w += rw + kerf;
            continue;
        }

        // Otwórz nowy pas poziomy wzdłuż X (wybierając orientację o mniejszej wysokości pasa)
        let mut new_opt: Option<(f64, f64, bool)> = None;
        for &(allowed, rw, rh, rot90) in &candidates {
            if !allowed {
                continue;
            }
            if rw + kerf <= bin_w + EPS && next_y + rh + kerf <= bin_h + EPS {
                if new_opt.is_none_or(|b| rh < b.1) {
                    new_opt = Some((rw, rh, rot90));
                }
            }
        }
        if let Some((rw, rh, rot90)) = new_opt {
            let bh = rh + kerf;
            placed.push(PlacedRectItem {
                part_idx: idx,
                x: 0.0,
                y: next_y,
                w: rw,
                h: rh,
                rotated_90: rot90,
            });
            shelves.push(Shelf {
                y: next_y,
                h: bh,
                used_w: rw + kerf,
            });
            next_y += bh;
        }
    }

    placed
}

/// Gilotyna preferująca pełne cięcia wzdłuż osi **Y** (`SplitVerticalFirst`):
/// po wstawieniu formatki o szerokości `bw` najpierw odcina prawy pas o pełnej wysokości `fr.h`,
/// a resztę u góry zostawia o szerokości `bw`.
fn run_guillotine_y(
    order: &[usize],
    items: &[RectItemSpec],
    bin_w: f64,
    bin_h: f64,
    kerf: f64,
    obs_bin: &[FreeRect],
    rule: GuillotineRule,
) -> Vec<PlacedRectItem> {
    let mut free = init_free_rects(bin_w, bin_h, obs_bin);
    let mut placed = Vec::with_capacity(order.len());

    for &idx in order {
        let it = &items[idx];
        let mut best_choice: Option<(usize, f64, f64, bool, (f64, f64))> = None;

        for (fi, &fr) in free.iter().enumerate() {
            let candidates = [
                (it.allow_0, it.length, it.width, false),
                (
                    it.allow_90 && (!it.allow_0 || (it.length - it.width).abs() > 1e-3),
                    it.width,
                    it.length,
                    true,
                ),
            ];
            for (allowed, rw, rh, rot90) in candidates {
                if !allowed {
                    continue;
                }
                let bw = rw + kerf;
                let bh = rh + kerf;
                if bw <= fr.w + EPS && bh <= fr.h + EPS {
                    let rem_x = (fr.w - bw).max(0.0);
                    let rem_y = (fr.h - bh).max(0.0);
                    let score = match rule {
                        GuillotineRule::BottomLeftX => (fr.x, fr.y),
                        GuillotineRule::BestShortAxisFit => (rem_x, rem_y),
                        GuillotineRule::BestAreaFit => ((fr.w * fr.h - bw * bh).max(0.0), fr.x),
                    };
                    let take = match best_choice {
                        None => true,
                        Some((_, _, _, _, bs)) => {
                            score.0 < bs.0 - EPS
                                || ((score.0 - bs.0).abs() <= EPS && score.1 < bs.1 - EPS)
                        }
                    };
                    if take {
                        best_choice = Some((fi, rw, rh, rot90, score));
                    }
                }
            }
        }

        if let Some((fi, rw, rh, rot90, _)) = best_choice {
            let fr = free.swap_remove(fi);
            let bw = rw + kerf;
            let bh = rh + kerf;

            if fr.w - bw > 1.0 {
                free.push(FreeRect {
                    x: fr.x + bw,
                    y: fr.y,
                    w: fr.w - bw,
                    h: fr.h,
                });
            }
            if fr.h - bh > 1.0 {
                free.push(FreeRect {
                    x: fr.x,
                    y: fr.y + bh,
                    w: bw,
                    h: fr.h - bh,
                });
            }

            placed.push(PlacedRectItem {
                part_idx: idx,
                x: fr.x,
                y: fr.y,
                w: rw,
                h: rh,
                rotated_90: rot90,
            });
        }
    }

    placed
}

/// Półkowy układacz wzdłuż osi Y (pełne cięcia gilotynowe na Y dla każdego pionowego pasa).
fn run_shelf_y(
    order: &[usize],
    items: &[RectItemSpec],
    bin_w: f64,
    bin_h: f64,
    kerf: f64,
) -> Vec<PlacedRectItem> {
    struct ColShelf {
        x: f64,
        w: f64,
        used_h: f64,
    }
    let mut cols: Vec<ColShelf> = Vec::new();
    let mut next_x = 0.0_f64;
    let mut placed = Vec::with_capacity(order.len());

    for &idx in order {
        let it = &items[idx];
        let candidates = [
            (it.allow_0, it.length, it.width, false),
            (
                it.allow_90 && (!it.allow_0 || (it.length - it.width).abs() > 1e-3),
                it.width,
                it.length,
                true,
            ),
        ];

        let mut best_col: Option<(usize, f64, f64, bool, f64)> = None;
        for (ci, col) in cols.iter().enumerate() {
            for &(allowed, rw, rh, rot90) in &candidates {
                if !allowed {
                    continue;
                }
                let bw = rw + kerf;
                let bh = rh + kerf;
                if col.used_h + bh <= bin_h + EPS && bw <= col.w + EPS {
                    let waste_w = col.w - bw;
                    if best_col.is_none_or(|b| waste_w < b.4) {
                        best_col = Some((ci, rw, rh, rot90, waste_w));
                    }
                }
            }
        }

        if let Some((ci, rw, rh, rot90, _)) = best_col {
            let col = &mut cols[ci];
            placed.push(PlacedRectItem {
                part_idx: idx,
                x: col.x,
                y: col.used_h,
                w: rw,
                h: rh,
                rotated_90: rot90,
            });
            col.used_h += rh + kerf;
            continue;
        }

        let mut new_opt: Option<(f64, f64, bool)> = None;
        for &(allowed, rw, rh, rot90) in &candidates {
            if !allowed {
                continue;
            }
            if rh + kerf <= bin_h + EPS && next_x + rw + kerf <= bin_w + EPS {
                if new_opt.is_none_or(|b| rw < b.0) {
                    new_opt = Some((rw, rh, rot90));
                }
            }
        }
        if let Some((rw, rh, rot90)) = new_opt {
            let bw = rw + kerf;
            placed.push(PlacedRectItem {
                part_idx: idx,
                x: next_x,
                y: 0.0,
                w: rw,
                h: rh,
                rotated_90: rot90,
            });
            cols.push(ColShelf {
                x: next_x,
                w: bw,
                used_h: rh + kerf,
            });
            next_x += bw;
        }
    }

    placed
}

fn build_placed_instance(
    part: &NestInputPart,
    copy_index: usize,
    sheet_x0: f64,
    sheet_y0: f64,
    rotated_90: bool,
) -> NestedPartInstance {
    let rot_deg: f64 = if rotated_90 { 90.0 } else { 0.0 };
    let rot_rad = rot_deg.to_radians();

    let raw_rot: Vec<[f64; 2]> = part
        .outer_contour
        .iter()
        .map(|&p| transform_pt(p, false, rot_rad, 0.0, 0.0))
        .collect();
    let (rmin_x, rmin_y, _, _) = poly_bbox(&raw_rot);
    let tx = sheet_x0 - rmin_x;
    let ty = sheet_y0 - rmin_y;

    build_instance_with_pose(part, copy_index, rot_deg, tx, ty, false)
}

fn build_instance_with_pose(
    part: &NestInputPart,
    copy_index: usize,
    rot_deg: f64,
    tx: f64,
    ty: f64,
    paired_slant: bool,
) -> NestedPartInstance {
    let rot_rad = rot_deg.to_radians();
    let transformed_contour: Vec<[f64; 2]> = part
        .outer_contour
        .iter()
        .map(|&p| transform_pt(p, false, rot_rad, tx, ty))
        .collect();
    let (min_x, min_y, max_x, max_y) = poly_bbox(&transformed_contour);
    let label_center = polygon_visual_center(&transformed_contour, min_x, min_y, max_x, max_y);

    NestedPartInstance {
        part_id: part.part_id,
        copy_index,
        name: part.name.clone(),
        reflected: false,
        rotation_deg: rot_deg,
        tx,
        ty,
        transformed_contour,
        label_center,
        bbox_w: (max_x - min_x).max(1.0),
        bbox_h: (max_y - min_y).max(1.0),
        area_mm2: part.area_mm2,
        paired_slant,
        inside_frame: false,
        frozen: false,
    }
}

/// Upraszcza kolejne współliniowe wierzchołki zamkniętego wielokąta (usuwa punkty pośrednie na bokach).
fn simplify_polygon_corners(pts: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut clean: Vec<[f64; 2]> = Vec::with_capacity(pts.len());
    for &p in pts {
        if clean
            .last()
            .is_some_and(|last| (p[0] - last[0]).hypot(p[1] - last[1]) < 0.25)
        {
            continue;
        }
        clean.push(p);
    }
    if clean.len() >= 2 {
        let first = clean[0];
        let last = *clean.last().unwrap();
        if (first[0] - last[0]).hypot(first[1] - last[1]) < 0.25 {
            clean.pop();
        }
    }
    if clean.len() < 3 {
        return clean;
    }

    let mut corners: Vec<[f64; 2]> = Vec::with_capacity(clean.len());
    let n = clean.len();
    for i in 0..n {
        let prev = clean[(i + n - 1) % n];
        let curr = clean[i];
        let next = clean[(i + 1) % n];
        let v1 = [curr[0] - prev[0], curr[1] - prev[1]];
        let v2 = [next[0] - curr[0], next[1] - curr[1]];
        let l1 = v1[0].hypot(v1[1]);
        let l2 = v2[0].hypot(v2[1]);
        if l1 < 1e-6 || l2 < 1e-6 {
            continue;
        }
        let cross = (v1[0] * v2[1] - v1[1] * v2[0]).abs() / (l1 * l2);
        let dot = (v1[0] * v2[0] + v1[1] * v2[1]) / (l1 * l2);
        // Zostaw wierzchołek, jeśli zmiana kierunku > ~2°
        if cross > 0.035 || dot < 0.0 {
            corners.push(curr);
        }
    }
    corners
}

/// Sprawdza, czy formatka skośna jest trójkątem prostokątnym lub trapezem (kwalifikacja do parowania
/// w trybie `Prostokąty / MaxRects`).
pub(crate) fn is_right_triangle_or_trapezoid(part: &NestInputPart) -> bool {
    if part.is_rectangular || !part.has_slanted_edge {
        return false;
    }
    let corners = simplify_polygon_corners(&part.outer_contour);
    let n = corners.len();
    if n != 3 && n != 4 {
        return false;
    }
    let mut ortho_edges = 0usize;
    let mut slant_edges = 0usize;
    for i in 0..n {
        let a = corners[i];
        let b = corners[(i + 1) % n];
        let dx = (b[0] - a[0]).abs();
        let dy = (b[1] - a[1]).abs();
        let len = dx.hypot(dy);
        if len < 2.0 {
            continue;
        }
        if dx / len < 0.035 || dy / len < 0.035 {
            ortho_edges += 1;
        } else {
            slant_edges += 1;
        }
    }
    if n == 3 {
        ortho_edges == 2 && slant_edges == 1
    } else {
        ortho_edges >= 2 && (slant_edges == 1 || slant_edges == 2)
    }
}

/// Czy formatka powinna zostać ułożona w szybkim przebiegu prostokątnym (`MaxRects` / `Gilotyna`).
pub(crate) fn is_rect_pass_eligible(part: &NestInputPart, cfg: &NestConfig) -> bool {
    if part.is_rectangular {
        return true;
    }
    cfg.engine_mode == NestEngineMode::MaxRects
        && cfg.pair_slanted_parts
        && is_right_triangle_or_trapezoid(part)
}

fn signed_area_2(poly: &[[f64; 2]]) -> f64 {
    let n = poly.len();
    let mut s = 0.0;
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        s += a[0] * b[1] - b[0] * a[1];
    }
    s
}

/// Zwraca najdłuższą krawędź skośną wielokąta jako `(mid_x, mid_y, out_nx, out_ny, len)`.
fn longest_slanted_edge(poly: &[[f64; 2]]) -> Option<(f64, f64, f64, f64, f64)> {
    let corners = simplify_polygon_corners(poly);
    let n = corners.len();
    if n < 3 {
        return None;
    }
    let ccw = signed_area_2(&corners) >= 0.0;
    let mut best: Option<(f64, f64, f64, f64, f64)> = None;
    for i in 0..n {
        let a = corners[i];
        let b = corners[(i + 1) % n];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let len = dx.hypot(dy);
        if len < 5.0 {
            continue;
        }
        if dx.abs() / len < 0.035 || dy.abs() / len < 0.035 {
            continue;
        }
        // Normalna zewnętrzna: dla CCW prawa normalna (dy, -dx)/len; dla CW lewa (-dy, dx)/len
        let (nx, ny) = if ccw {
            (dy / len, -dx / len)
        } else {
            (-dy / len, dx / len)
        };
        let mx = 0.5 * (a[0] + b[0]);
        let my = 0.5 * (a[1] + b[1]);
        if best.is_none_or(|b_old| len > b_old.4) {
            best = Some((mx, my, nx, ny, len));
        }
    }
    best
}

fn point_in_poly(pt: [f64; 2], poly: &[[f64; 2]]) -> bool {
    let mut inside = false;
    let n = poly.len();
    let mut j = n.saturating_sub(1);
    for i in 0..n {
        let pi = poly[i];
        let pj = poly[j];
        let cond = (pi[1] > pt[1]) != (pj[1] > pt[1]);
        if cond {
            let x_int = (pj[0] - pi[0]) * (pt[1] - pi[1]) / (pj[1] - pi[1] + 1e-18) + pi[0];
            if pt[0] < x_int {
                inside = !inside;
            }
        }
        j = i;
    }
    inside
}

fn orient2d(a: [f64; 2], b: [f64; 2], c: [f64; 2]) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn segments_intersect(a1: [f64; 2], a2: [f64; 2], b1: [f64; 2], b2: [f64; 2]) -> bool {
    let o1 = orient2d(a1, a2, b1);
    let o2 = orient2d(a1, a2, b2);
    let o3 = orient2d(b1, b2, a1);
    let o4 = orient2d(b1, b2, a2);
    (o1 * o2 < 0.0) && (o3 * o4 < 0.0)
}

fn point_seg_dist_sq(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let vx = b[0] - a[0];
    let vy = b[1] - a[1];
    let l2 = vx * vx + vy * vy;
    if l2 < 1e-12 {
        return (p[0] - a[0]).powi(2) + (p[1] - a[1]).powi(2);
    }
    let t = (((p[0] - a[0]) * vx + (p[1] - a[1]) * vy) / l2).clamp(0.0, 1.0);
    let px = a[0] + t * vx;
    let py = a[1] + t * vy;
    (p[0] - px).powi(2) + (p[1] - py).powi(2)
}

/// Zwraca `true`, jeśli dwa wielokąty nachodzą na siebie lub ich minimalny dystans jest mniejszy niż `min_sep`.
fn polygons_violate_clearance(a: &[[f64; 2]], b: &[[f64; 2]], min_sep: f64) -> bool {
    let (ax0, ay0, ax1, ay1) = poly_bbox(a);
    let (bx0, by0, bx1, by1) = poly_bbox(b);
    if ax1 + min_sep <= bx0 || bx1 + min_sep <= ax0 || ay1 + min_sep <= by0 || by1 + min_sep <= ay0 {
        return false;
    }

    let na = a.len();
    let nb = b.len();
    for &p in a {
        if point_in_poly(p, b) {
            return true;
        }
    }
    for &p in b {
        if point_in_poly(p, a) {
            return true;
        }
    }
    for i in 0..na {
        let a1 = a[i];
        let a2 = a[(i + 1) % na];
        for j in 0..nb {
            let b1 = b[j];
            let b2 = b[(j + 1) % nb];
            if segments_intersect(a1, a2, b1, b2) {
                return true;
            }
        }
    }

    let min_sep_sq = min_sep * min_sep;
    for &p in a {
        for j in 0..nb {
            if point_seg_dist_sq(p, b[j], b[(j + 1) % nb]) < min_sep_sq {
                return true;
            }
        }
    }
    for &p in b {
        for i in 0..na {
            if point_seg_dist_sq(p, a[i], a[(i + 1) % na]) < min_sep_sq {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Debug)]
struct SlantPairSpec {
    part_a_idx: usize,
    part_b_idx: usize,
    /// Wymiary połączonego wirtualnego prostokąta.
    pair_w: f64,
    pair_h: f64,
    /// Przesunięcia w lokalnym układzie pary `[0, pair_w] × [0, pair_h]`:
    /// A ma kąt 0°, B ma kąt 180° (zawsze bez odbicia lustrzanego).
    a_tx: f64,
    a_ty: f64,
    b_tx: f64,
    b_ty: f64,
    allow_0: bool,
    allow_90: bool,
    /// Wskaźnik wypełnienia obwiedni pary (im wyższy, tym czystszy prostokąt).
    fill_ratio: f64,
    /// Zaoszczędzona powierzchnia obwiedni (mm²).
    saved_bbox_area: f64,
}

/// Próbuje sparować dwie formatki skośne `A` (0°) i `B` (180°, bez odbicia lustrzanego) w jeden
/// prostokąt mieszczący się w arkuszu i zgodny z kierunkiem słoja.
#[allow(clippy::too_many_arguments)]
fn try_pair_two_slants_180(
    part_a_idx: usize,
    part_a: &NestInputPart,
    part_b_idx: usize,
    part_b: &NestInputPart,
    usable_l: f64,
    usable_w: f64,
    kerf: f64,
    cfg: &NestConfig,
) -> Option<SlantPairSpec> {
    // Identyczny kierunek usłojenia (Length↔Length, Width↔Width, None↔None)
    if part_a.grain != part_b.grain {
        return None;
    }

    let (a_ok0, a_ok90) = allowed_orientations(part_a, cfg.rotation_mode);
    let (b_ok0, b_ok90) = allowed_orientations(part_b, cfg.rotation_mode);
    let allow_0 = a_ok0 && b_ok0;
    let allow_90 = a_ok90 && b_ok90;
    if !allow_0 && !allow_90 {
        return None;
    }

    // Wielokąt A w kącie 0° i B obrócony dokładnie o 180° (bez odbicia lustrzanego!)
    let poly_a: Vec<[f64; 2]> = part_a.outer_contour.clone();
    let poly_b_180: Vec<[f64; 2]> = part_b
        .outer_contour
        .iter()
        .map(|&p| transform_pt(p, false, std::f64::consts::PI, 0.0, 0.0))
        .collect();

    let (mx_a, my_a, nx_a, ny_a, len_a) = longest_slanted_edge(&poly_a)?;
    let (mx_b, my_b, nx_b, ny_b, len_b) = longest_slanted_edge(&poly_b_180)?;

    // Krawędzie skośne muszą być zwrócone naprzeciwko siebie (zbliżony kąt skosu)
    let normal_dot = nx_a * nx_b + ny_a * ny_b;
    if normal_dot > -0.94 {
        return None;
    }

    let tx_tan = -ny_a;
    let ty_tan = nx_a;
    let min_sep = (kerf + 0.05).max(0.05);
    let separate_bbox_sum = part_a.length * part_a.width + part_b.length * part_b.width;

    // Przesunięcia styczne wzdłuż skosu (środek + wyrównanie do końców dla mniejszego skosu z marginesem)
    let half_diff = 0.5 * (len_a - len_b).abs();
    let mut tang_offsets = vec![0.0_f64];
    if half_diff > 1.0 {
        for &frac in &[-1.0_f64, -0.5, 0.5, 1.0] {
            tang_offsets.push(frac * half_diff);
        }
    }

    let max_push = part_a.length.hypot(part_a.width) + part_b.length.hypot(part_b.width) + min_sep * 2.0;
    let mut best: Option<SlantPairSpec> = None;

    for s in tang_offsets {
        // Bazowe przesunięcie B tak, aby środki skośnych krawędzi się pokryły + przesunięcie styczne `s`
        let base_dx = mx_a - mx_b + s * tx_tan;
        let base_dy = my_a - my_b + s * ty_tan;

        // Szukanie binarnego minimalnego odsunięcia `d` wzdłuż normalnej `na` zapewniającego luz `min_sep`
        let mut lo = 0.0_f64;
        let mut hi = min_sep.max(2.0);
        let mut shifted_b = vec![[0.0; 2]; poly_b_180.len()];

        let eval_violates = |d: f64, buf: &mut [[f64; 2]]| -> bool {
            let dx = base_dx + d * nx_a;
            let dy = base_dy + d * ny_a;
            for (dst, &src) in buf.iter_mut().zip(poly_b_180.iter()) {
                *dst = [src[0] + dx, src[1] + dy];
            }
            polygons_violate_clearance(&poly_a, buf, min_sep)
        };

        while eval_violates(hi, &mut shifted_b) {
            lo = hi;
            hi *= 2.0;
            if hi > max_push {
                break;
            }
        }
        if hi > max_push {
            continue;
        }
        for _ in 0..14 {
            let mid = 0.5 * (lo + hi);
            if eval_violates(mid, &mut shifted_b) {
                lo = mid;
            } else {
                hi = mid;
            }
        }

        let dx = base_dx + hi * nx_a;
        let dy = base_dy + hi * ny_a;
        for (dst, &src) in shifted_b.iter_mut().zip(poly_b_180.iter()) {
            *dst = [src[0] + dx, src[1] + dy];
        }

        let (ax0, ay0, ax1, ay1) = poly_bbox(&poly_a);
        let (bx0, by0, bx1, by1) = poly_bbox(&shifted_b);
        let min_x = ax0.min(bx0);
        let min_y = ay0.min(by0);
        let max_x = ax1.max(bx1);
        let max_y = ay1.max(by1);
        let pair_w = max_x - min_x;
        let pair_h = max_y - min_y;

        // Połączona para musi się zmieścić na arkuszu (w dozwolonej orientacji)
        let fits_0 = allow_0 && pair_w <= usable_l + EPS && pair_h <= usable_w + EPS;
        let fits_90 = allow_90 && pair_h <= usable_l + EPS && pair_w <= usable_w + EPS;
        if !fits_0 && !fits_90 {
            continue;
        }

        let pair_bbox_area = pair_w * pair_h;
        // Wystarczy realny zysk powierzchni względem dwóch osobnych prostokątów (>1%)
        if pair_bbox_area >= separate_bbox_sum * 0.99 {
            continue;
        }

        let saved = separate_bbox_sum - pair_bbox_area;
        let fill_ratio = (part_a.area_mm2 + part_b.area_mm2) / pair_bbox_area.max(1.0);
        let cand = SlantPairSpec {
            part_a_idx,
            part_b_idx,
            pair_w,
            pair_h,
            a_tx: -min_x,
            a_ty: -min_y,
            b_tx: dx - min_x,
            b_ty: dy - min_y,
            allow_0,
            allow_90,
            fill_ratio,
            saved_bbox_area: saved,
        };

        if best
            .as_ref()
            .is_none_or(|b_old| cand.saved_bbox_area > b_old.saved_bbox_area + 1e-3)
        {
            best = Some(cand);
        }
    }

    best
}

enum RectPackUnit {
    Single(usize),
    SlantPair(SlantPairSpec),
}

/// Pakuje formatki z `part_demands` na jedną konkretną płytę (np. płytę z zamrożonymi
/// elementami lub arkusz z `Arkusze`), zwracając gotowy `NestedSheet`.
/// W trybie `Prostokąty` (`MaxRects`) przy włączonym `pair_slanted_parts` paruje także
/// trójkąty prostokątne i trapezy (w tym różne `part_id`) obrotem 180° w wirtualne prostokąty,
/// a niesparowane skosy układa w tym samym przebiegu jako obwiednie prostokątne.
#[allow(clippy::too_many_arguments)]
pub fn pack_rectangular_sheet_with_demands(
    sheet_index: usize,
    material_group: &str,
    sheet_length: f64,
    sheet_width: f64,
    stock_entry: Option<&StockSheetEntry>,
    frozen_on_sheet: &[NestedPartInstance],
    fit_parts: &[NestInputPart],
    part_demands: &mut HashMap<u64, usize>,
    copy_counters: &mut HashMap<u64, usize>,
    cfg: &NestConfig,
) -> Option<NestedSheet> {
    let trim = cfg.trim_mm.max(0.0);
    let kerf = cfg.kerf_mm.max(0.0);
    let usable_l = (sheet_length - 2.0 * trim).max(0.0);
    let usable_w = (sheet_width - 2.0 * trim).max(0.0);

    let mut items: Vec<RectItemSpec> = Vec::new();
    let mut units: Vec<RectPackUnit> = Vec::new();

    // 1. W trybie `Prostokąty` z włączonym parowaniem skosów: najpierw zachłannie sparuj
    // trójkąty prostokątne i trapezy (również różne part_id) obrotem 180° bez odbicia lustrzanego.
    let mut rem_slant_demands: HashMap<usize, usize> = HashMap::new();
    if cfg.engine_mode == NestEngineMode::MaxRects && cfg.pair_slanted_parts {
        let mut slant_indices: Vec<usize> = Vec::new();
        for (p_idx, p) in fit_parts.iter().enumerate() {
            if is_right_triangle_or_trapezoid(p) {
                let qty = part_demands.get(&p.part_id).copied().unwrap_or(0);
                if qty > 0 {
                    slant_indices.push(p_idx);
                    rem_slant_demands.insert(p_idx, qty);
                }
            }
        }

        if !slant_indices.is_empty() {
            let mut candidates: Vec<SlantPairSpec> = Vec::new();
            for i in 0..slant_indices.len() {
                let idx_a = slant_indices[i];
                for &idx_b in &slant_indices[i..] {
                    if idx_a == idx_b && rem_slant_demands.get(&idx_a).copied().unwrap_or(0) < 2 {
                        continue;
                    }
                    if let Some(spec) = try_pair_two_slants_180(
                        idx_a,
                        &fit_parts[idx_a],
                        idx_b,
                        &fit_parts[idx_b],
                        usable_l,
                        usable_w,
                        kerf,
                        cfg,
                    ) {
                        candidates.push(spec);
                    }
                }
            }

            // Priorytet: najwyższy współczynnik wypełnienia prostokąta, następnie największy zysk powierzchni
            candidates.sort_by(|a, b| {
                b.fill_ratio
                    .total_cmp(&a.fill_ratio)
                    .then_with(|| b.saved_bbox_area.total_cmp(&a.saved_bbox_area))
            });

            for spec in candidates {
                let pairs_possible = if spec.part_a_idx == spec.part_b_idx {
                    rem_slant_demands.get(&spec.part_a_idx).copied().unwrap_or(0) / 2
                } else {
                    rem_slant_demands
                        .get(&spec.part_a_idx)
                        .copied()
                        .unwrap_or(0)
                        .min(rem_slant_demands.get(&spec.part_b_idx).copied().unwrap_or(0))
                };
                if pairs_possible == 0 {
                    continue;
                }
                if spec.part_a_idx == spec.part_b_idx {
                    *rem_slant_demands.get_mut(&spec.part_a_idx).unwrap() -= pairs_possible * 2;
                } else {
                    *rem_slant_demands.get_mut(&spec.part_a_idx).unwrap() -= pairs_possible;
                    *rem_slant_demands.get_mut(&spec.part_b_idx).unwrap() -= pairs_possible;
                }
                for _ in 0..pairs_possible {
                    items.push(RectItemSpec {
                        length: spec.pair_w,
                        width: spec.pair_h,
                        allow_0: spec.allow_0,
                        allow_90: spec.allow_90,
                        area: spec.pair_w * spec.pair_h,
                    });
                    units.push(RectPackUnit::SlantPair(spec.clone()));
                }
            }
        }
    }

    // 2. Dodaj standardowe formatki prostokątne ORAZ pozostałe niesparowane skosy (jako obwiednie)
    for (p_idx, p) in fit_parts.iter().enumerate() {
        let qty = if p.is_rectangular {
            part_demands.get(&p.part_id).copied().unwrap_or(0)
        } else if cfg.engine_mode == NestEngineMode::MaxRects && cfg.pair_slanted_parts {
            rem_slant_demands.get(&p_idx).copied().unwrap_or(0)
        } else {
            0
        };
        if qty == 0 {
            continue;
        }
        let (allow_0, allow_90) = allowed_orientations(p, cfg.rotation_mode);
        let fits_0 = allow_0 && p.length <= usable_l + EPS && p.width <= usable_w + EPS;
        let fits_90 = allow_90 && p.width <= usable_l + EPS && p.length <= usable_w + EPS;
        if !fits_0 && !fits_90 {
            continue;
        }
        for _ in 0..qty {
            items.push(RectItemSpec {
                length: p.length,
                width: p.width,
                allow_0,
                allow_90,
                area: p.length * p.width,
            });
            units.push(RectPackUnit::Single(p_idx));
        }
    }

    if items.is_empty() && frozen_on_sheet.is_empty() {
        return None;
    }

    let obstacles: Vec<[f64; 4]> = frozen_on_sheet
        .iter()
        .map(|f| {
            let (x0, y0, x1, y1) = poly_bbox(&f.transformed_contour);
            [x0, y0, x1, y1]
        })
        .collect();

    let packed = if items.is_empty() {
        Vec::new()
    } else {
        pack_best_single_bin(
            &items,
            sheet_length,
            sheet_width,
            trim,
            kerf,
            &obstacles,
            cfg.engine_mode,
        )
    };

    if packed.is_empty() && frozen_on_sheet.is_empty() {
        return None;
    }

    let mut placed: Vec<NestedPartInstance> =
        Vec::with_capacity(packed.len() * 2 + frozen_on_sheet.len());
    let mut used_area_mm2 = 0.0_f64;
    let mut mirrored_instances = 0usize;
    let mut paired_instances = 0usize;
    let mut frame_nested_instances = 0usize;

    for pr in packed {
        match &units[pr.part_idx] {
            RectPackUnit::Single(p_idx) => {
                let p = &fit_parts[*p_idx];
                if let Some(q) = part_demands.get_mut(&p.part_id) {
                    if *q == 0 {
                        continue;
                    }
                    *q -= 1;
                }
                let c_ent = copy_counters.entry(p.part_id).or_insert(0);
                *c_ent += 1;
                let inst =
                    build_placed_instance(p, *c_ent, trim + pr.x, trim + pr.y, pr.rotated_90);
                used_area_mm2 += inst.area_mm2;
                placed.push(inst);
            }
            RectPackUnit::SlantPair(spec) => {
                let pa = &fit_parts[spec.part_a_idx];
                let pb = &fit_parts[spec.part_b_idx];
                let can_take = if pa.part_id == pb.part_id {
                    part_demands.get(&pa.part_id).copied().unwrap_or(0) >= 2
                } else {
                    part_demands.get(&pa.part_id).copied().unwrap_or(0) >= 1
                        && part_demands.get(&pb.part_id).copied().unwrap_or(0) >= 1
                };
                if !can_take {
                    continue;
                }
                if let Some(qa) = part_demands.get_mut(&pa.part_id) {
                    *qa -= 1;
                }
                if let Some(qb) = part_demands.get_mut(&pb.part_id) {
                    *qb -= 1;
                }

                let sx0 = trim + pr.x;
                let sy0 = trim + pr.y;
                let (rot_a, tx_a, ty_a, rot_b, tx_b, ty_b) = if pr.rotated_90 {
                    (
                        90.0_f64,
                        sx0 + spec.pair_h - spec.a_ty,
                        sy0 + spec.a_tx,
                        270.0_f64,
                        sx0 + spec.pair_h - spec.b_ty,
                        sy0 + spec.b_tx,
                    )
                } else {
                    (
                        0.0_f64,
                        sx0 + spec.a_tx,
                        sy0 + spec.a_ty,
                        180.0_f64,
                        sx0 + spec.b_tx,
                        sy0 + spec.b_ty,
                    )
                };

                let ca = copy_counters.entry(pa.part_id).or_insert(0);
                *ca += 1;
                let inst_a = build_instance_with_pose(pa, *ca, rot_a, tx_a, ty_a, true);
                let cb = copy_counters.entry(pb.part_id).or_insert(0);
                *cb += 1;
                let inst_b = build_instance_with_pose(pb, *cb, rot_b, tx_b, ty_b, true);

                used_area_mm2 += inst_a.area_mm2 + inst_b.area_mm2;
                paired_instances += 2;
                placed.push(inst_a);
                placed.push(inst_b);
            }
        }
    }

    for f in frozen_on_sheet {
        let mut inst = f.clone();
        inst.frozen = true;
        let c_ent = copy_counters.entry(inst.part_id).or_insert(0);
        *c_ent += 1;
        inst.copy_index = *c_ent;
        used_area_mm2 += inst.area_mm2;
        if inst.reflected {
            mirrored_instances += 1;
        }
        if inst.paired_slant {
            paired_instances += 1;
        }
        if inst.inside_frame {
            frame_nested_instances += 1;
        }
        placed.push(inst);
    }

    let sheet_area_mm2 = (sheet_length * sheet_width).max(1.0);
    let utilization_pct = (used_area_mm2 / sheet_area_mm2 * 100.0).min(100.0);
    let waste_m2 = ((sheet_area_mm2 - used_area_mm2).max(0.0)) * 1e-6;

    placed.sort_by(|a, b| {
        a.label_center[0]
            .total_cmp(&b.label_center[0])
            .then_with(|| a.label_center[1].total_cmp(&b.label_center[1]))
    });

    Some(NestedSheet {
        sheet_index,
        material_group: material_group.to_string(),
        sheet_length,
        sheet_width,
        trim_mm: trim,
        placed,
        used_area_mm2,
        utilization_pct,
        waste_m2,
        paired_instances,
        frame_nested_instances,
        mirrored_instances,
        stock_sheet_id: stock_entry.map(|s| s.id),
        stock_sheet_name: stock_entry.map(|s| s.name.clone()),
        sheet_contour: None,
        remnants: Vec::new(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxf_writer::DxfScene;

    fn make_rect_part(id: u64, name: &str, l: f64, w: f64, qty: usize, grain: GrainDirection) -> NestInputPart {
        NestInputPart {
            part_id: id,
            name: name.to_string(),
            material_group: "Biały 18mm".to_string(),
            length: l,
            width: w,
            thickness: 18.0,
            grain,
            quantity: qty,
            outer_contour: vec![[0.0, 0.0], [l, 0.0], [l, w], [0.0, w]],
            inner_holes: Vec::new(),
            area_mm2: l * w,
            is_rectangular: true,
            has_slanted_edge: false,
            has_asymmetric_ops: false,
            mirror_override: None,
            rotation_90_override: None,
            edges: crate::model::EdgeBanding::default(),
            banded_outline: Vec::new(),
            scene: DxfScene {
                width_x: l,
                height_y: w,
                layers: Vec::new(),
                entities: Vec::new(),
            },
        }
    }

    #[test]
    fn maxrects_packs_rectangles_with_exact_trim_kerf_and_grain() {
        let p1 = make_rect_part(1, "BOK_720", 720.0, 560.0, 6, GrainDirection::Length);
        let p2 = make_rect_part(2, "POLKA_564", 564.0, 520.0, 6, GrainDirection::None);
        let parts = vec![p1.clone(), p2.clone()];

        let mut demands = HashMap::from([(1, 6), (2, 6)]);
        let mut counters = HashMap::new();
        let cfg = NestConfig {
            engine_mode: NestEngineMode::MaxRects,
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            kerf_mm: 12.0,
            ..NestConfig::default()
        };

        let sheet = pack_rectangular_sheet_with_demands(
            0,
            "Biały 18mm",
            2800.0,
            2070.0,
            None,
            &[],
            &parts,
            &mut demands,
            &mut counters,
            &cfg,
        )
        .expect("sheet packed");

        assert_eq!(sheet.placed.len(), 12);
        assert_eq!(demands[&1], 0);
        assert_eq!(demands[&2], 0);

        for (i, a) in sheet.placed.iter().enumerate() {
            let (ax0, ay0, ax1, ay1) = poly_bbox(&a.transformed_contour);
            assert!(ax0 >= 10.0 - 1e-4 && ay0 >= 10.0 - 1e-4);
            assert!(ax1 <= 2790.0 + 1e-4 && ay1 <= 2060.0 + 1e-4);
            if a.part_id == 1 {
                assert!((a.rotation_deg - 0.0).abs() < 1e-3);
            }
            for b in &sheet.placed[i + 1..] {
                let (bx0, by0, bx1, by1) = poly_bbox(&b.transformed_contour);
                let sep_x = (ax0 - bx1).max(bx0 - ax1);
                let sep_y = (ay0 - by1).max(by0 - ay1);
                assert!(
                    sep_x >= 12.0 - 1e-3 || sep_y >= 12.0 - 1e-3,
                    "Overlap/kerf violation between {} and {}",
                    a.name,
                    b.name
                );
            }
        }
    }

    #[test]
    fn guillotine_x_packs_clean_horizontal_strips() {
        let p1 = make_rect_part(1, "FRONT_716x396", 716.0, 396.0, 10, GrainDirection::Length);
        let parts = vec![p1];
        let mut demands = HashMap::from([(1, 10)]);
        let mut counters = HashMap::new();
        let cfg = NestConfig {
            engine_mode: NestEngineMode::GuillotineX,
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            kerf_mm: 12.0,
            ..NestConfig::default()
        };

        let sheet = pack_rectangular_sheet_with_demands(
            0,
            "Biały 18mm",
            2800.0,
            2070.0,
            None,
            &[],
            &parts,
            &mut demands,
            &mut counters,
            &cfg,
        )
        .expect("guillotine sheet");

        assert_eq!(sheet.placed.len(), 10);
        // W pasach X o wysokości 396 mm powinny powstać maksymalnie 3 poziomy Y (3 * 716 fit in 2780)
        let mut ys: Vec<i64> = sheet
            .placed
            .iter()
            .map(|p| poly_bbox(&p.transformed_contour).1.round() as i64)
            .collect();
        ys.sort();
        ys.dedup();
        assert!(ys.len() <= 4, "Expected clean horizontal X-strips, got ys={ys:?}");
    }

    #[test]
    fn guillotine_y_packs_clean_vertical_strips() {
        let p1 = make_rect_part(1, "BOK_396x716", 396.0, 716.0, 10, GrainDirection::Length);
        let parts = vec![p1];
        let mut demands = HashMap::from([(1, 10)]);
        let mut counters = HashMap::new();
        let cfg = NestConfig {
            engine_mode: NestEngineMode::GuillotineY,
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            kerf_mm: 12.0,
            ..NestConfig::default()
        };

        let sheet = pack_rectangular_sheet_with_demands(
            0,
            "Biały 18mm",
            2800.0,
            2070.0,
            None,
            &[],
            &parts,
            &mut demands,
            &mut counters,
            &cfg,
        )
        .expect("guillotine y sheet");

        assert_eq!(sheet.placed.len(), 10);
        let mut xs: Vec<i64> = sheet
            .placed
            .iter()
            .map(|p| poly_bbox(&p.transformed_contour).0.round() as i64)
            .collect();
        xs.sort();
        xs.dedup();
        assert!(xs.len() <= 5, "Expected clean vertical Y-strips, got xs={xs:?}");
    }

    fn make_slant_part(
        id: u64,
        name: &str,
        contour: Vec<[f64; 2]>,
        qty: usize,
        grain: GrainDirection,
    ) -> NestInputPart {
        let (x0, y0, x1, y1) = poly_bbox(&contour);
        let l = x1 - x0;
        let w = y1 - y0;
        let area = signed_area_2(&contour).abs() * 0.5;
        NestInputPart {
            part_id: id,
            name: name.to_string(),
            material_group: "Biały 18mm".to_string(),
            thickness: 18.0,
            grain,
            quantity: qty,
            outer_contour: contour,
            inner_holes: Vec::new(),
            scene: DxfScene {
                width_x: l,
                height_y: w,
                layers: Vec::new(),
                entities: Vec::new(),
            },
            length: l,
            width: w,
            area_mm2: area,
            is_rectangular: false,
            has_slanted_edge: true,
            has_asymmetric_ops: false,
            mirror_override: None,
            rotation_90_override: None,
            edges: crate::model::EdgeBanding::default(),
            banded_outline: Vec::new(),
        }
    }

    #[test]
    fn maxrects_pairs_different_trapezoids_by_180_rotation_and_packs_unpaired_leftover() {
        // Dwa RÓŻNE trapezy prostokątne o tym samym kącie skosu (nachylenie -3/8) i tym samym słoju Length:
        // A: 800×500 (prawy bok 200 -> skos od (800,200) do (0,500)),
        // B: 600×375 (prawy bok 150 -> skos od (600,150) do (0,375), krótszy z marginesem)
        // Plus trzecia sztuka C (trójkąt prostokątny 500×500 bez pary, inny słój Width) -> układa się jako obwiednia
        let trap_a4 = make_slant_part(
            10,
            "SKOS_DUZY",
            vec![[0.0, 0.0], [800.0, 0.0], [800.0, 200.0], [0.0, 500.0]],
            1,
            GrainDirection::Length,
        );
        let trap_b4 = make_slant_part(
            11,
            "SKOS_MALY",
            vec![[0.0, 0.0], [600.0, 0.0], [600.0, 150.0], [0.0, 375.0]],
            1,
            GrainDirection::Length,
        );
        let tri_c = make_slant_part(
            12,
            "TROJKAT_INNY_SLOJ",
            vec![[0.0, 0.0], [500.0, 0.0], [0.0, 500.0]],
            1,
            GrainDirection::Width,
        );
        assert!(is_right_triangle_or_trapezoid(&trap_a4));
        assert!(is_right_triangle_or_trapezoid(&trap_b4));
        assert!(is_right_triangle_or_trapezoid(&tri_c));

        let parts = vec![trap_a4, trap_b4, tri_c];
        let mut demands = HashMap::from([(10, 1), (11, 1), (12, 1)]);
        let mut counters = HashMap::new();
        let cfg = NestConfig {
            engine_mode: NestEngineMode::MaxRects,
            pair_slanted_parts: true,
            allow_mirror: true, // mimo true, parowanie MaxRects ma być WYŁĄCZNIE przez obrót bez odbicia
            sheet_length: 2800.0,
            sheet_width: 2070.0,
            trim_mm: 10.0,
            kerf_mm: 12.0,
            ..NestConfig::default()
        };

        // W Gilotynie X skosy NIE są brane do przebiegu prostokątnego
        let mut gcfg = cfg.clone();
        gcfg.engine_mode = NestEngineMode::GuillotineX;
        assert!(!is_rect_pass_eligible(&parts[0], &gcfg));
        assert!(is_rect_pass_eligible(&parts[0], &cfg));

        let sheet = pack_rectangular_sheet_with_demands(
            0,
            "Biały 18mm",
            2800.0,
            2070.0,
            None,
            &[],
            &parts,
            &mut demands,
            &mut counters,
            &cfg,
        )
        .expect("maxrects with slant pairs");

        // Wszystkie 3 formatki ułożone na jednej płycie (2 sparowane + 1 niesparowany trójkąt)
        assert_eq!(sheet.placed.len(), 3);
        assert_eq!(sheet.paired_instances, 2);
        assert_eq!(sheet.mirrored_instances, 0);
        assert!(demands.values().all(|&q| q == 0));

        // Żadna formatka nie może mieć odbicia lustrzanego, a para (10 i 11) ma różnicę kąta 180°
        for inst in &sheet.placed {
            assert!(!inst.reflected, "MaxRects slant pairing must never mirror");
        }
        let inst_a = sheet.placed.iter().find(|p| p.part_id == 10).unwrap();
        let inst_b = sheet.placed.iter().find(|p| p.part_id == 11).unwrap();
        let inst_c = sheet.placed.iter().find(|p| p.part_id == 12).unwrap();
        assert!(inst_a.paired_slant && inst_b.paired_slant);
        assert!(!inst_c.paired_slant);
        assert!(
            ((inst_b.rotation_deg - inst_a.rotation_deg).abs() - 180.0).abs() < 1e-3,
            "Expected 180° relative rotation, got {} and {}",
            inst_a.rotation_deg,
            inst_b.rotation_deg
        );
        // Sprawdź dokładny brak kolizji z kerf=12mm między sparowanymi A i B
        assert!(
            !polygons_violate_clearance(
                &inst_a.transformed_contour,
                &inst_b.transformed_contour,
                11.95
            ),
            "Paired slanted parts violate kerf clearance!"
        );
    }
}
