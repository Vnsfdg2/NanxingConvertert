use crate::mill_planner::{MillPass, plan_operation_passes};
use crate::model::{
    GrainDirection, Operation, PanelProgram, Point2, groove_uses_saw_blade,
    rabbet_saw_pass_y_coords, tessellate_loop,
};

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn fmt_num(v: f64) -> String {
    let clean = if v.abs() < 1e-6 { 0.0 } else { v };
    let s = format!("{:.4}", clean);
    let trimmed = s.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-0" {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn render_scx_xml(panel: &PanelProgram) -> String {
    render_scx_xml_full(panel, 4.0, 12.0, 12.0, 12.0)
}

pub fn render_scx_xml_with_saw_limits(
    panel: &PanelProgram,
    saw_blade_thickness: f64,
    max_saw_groove_width: f64,
) -> String {
    render_scx_xml_full(panel, saw_blade_thickness, max_saw_groove_width, 12.0, 12.0)
}

pub fn render_scx_xml_full(
    panel: &PanelProgram,
    saw_blade_thickness: f64,
    max_saw_groove_width: f64,
    top_router_dia: f64,
    bottom_spindle_dia: f64,
) -> String {
    let mut out = String::with_capacity(4096);
    out.push_str("<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n");
    out.push_str("<Root Cad=\"BuiltInCad\" version=\"2.0\">\r\n");
    out.push_str("  <Project>\r\n");
    out.push_str("    <Panels>\r\n");

    let mut extra_attrs = String::new();
    if let Some(ref mat) = panel.material {
        if !mat.trim().is_empty() {
            extra_attrs.push_str(&format!(" Material=\"{}\"", xml_escape(mat)));
        }
    }
    match panel.grain {
        GrainDirection::Length => extra_attrs.push_str(" Grain=\"L\""),
        GrainDirection::Width => extra_attrs.push_str(" Grain=\"W\""),
        GrainDirection::None => {}
    }

    out.push_str(&format!(
        "      <Panel IsProduce=\"true\" ID=\"{}\" Name=\"{}\" Length=\"{}\" Width=\"{}\" Thickness=\"{}\"{} MachiningPoint=\"1\">\r\n",
        xml_escape(&panel.id),
        xml_escape(&panel.name),
        fmt_num(panel.length),
        fmt_num(panel.width),
        fmt_num(panel.thickness),
        extra_attrs
    ));

    // <Outline> — jeśli kontur ma łuki `bulge`, rozwijamy je do gładkich punktów dla podglądu operatora w NangXinPCDrillCAM
    out.push_str("        <Outline>\r\n");
    let has_bulges = panel.outline.iter().any(|p| p.bulge.abs() > 1e-6);
    if has_bulges {
        for q in tessellate_loop(&panel.outline, 10.0) {
            out.push_str(&format!(
                "          <Point X=\"{}\" Y=\"{}\" />\r\n",
                fmt_num(q[0]),
                fmt_num(q[1])
            ));
        }
    } else {
        for pt in &panel.outline {
            if let Some(r2) = pt.radius2 {
                out.push_str(&format!(
                    "          <Point X=\"{}\" Y=\"{}\" Radius2=\"{}\" />\r\n",
                    fmt_num(pt.x),
                    fmt_num(pt.y),
                    fmt_num(r2)
                ));
            } else {
                out.push_str(&format!(
                    "          <Point X=\"{}\" Y=\"{}\" />\r\n",
                    fmt_num(pt.x),
                    fmt_num(pt.y)
                ));
            }
        }
    }
    out.push_str("        </Outline>\r\n");
    out.push_str("        <Innerlines />\r\n");

    // <Machines>
    if panel.operations.is_empty() {
        out.push_str("        <Machines />\r\n");
    } else {
        out.push_str("        <Machines>\r\n");
        for op in &panel.operations {
            match op {
                Operation::HorizontalDrill {
                    face,
                    x,
                    y,
                    z,
                    diameter,
                    depth,
                } => {
                    out.push_str(&format!(
                        "          <Machining Type=\"1\" IsGenCode=\"2\" Face=\"{}\" X=\"{}\" Y=\"{}\" Z=\"{}\" Diameter=\"{}\" Depth=\"{}\" />\r\n",
                        face,
                        fmt_num(*x),
                        fmt_num(*y),
                        fmt_num(*z),
                        fmt_num(*diameter),
                        fmt_num(*depth),
                    ));
                }
                Operation::VerticalDrill {
                    face,
                    x,
                    y,
                    diameter,
                    depth,
                    ..
                } => {
                    out.push_str(&format!(
                        "          <Machining Type=\"2\" IsGenCode=\"2\" Face=\"{}\" X=\"{}\" Y=\"{}\" Diameter=\"{}\" Depth=\"{}\" />\r\n",
                        face,
                        fmt_num(*x),
                        fmt_num(*y),
                        fmt_num(*diameter),
                        fmt_num(*depth),
                    ));
                }
                Operation::LamelloP14 {
                    face,
                    direction,
                    x,
                    y,
                    z,
                    length,
                    width,
                    max_depth,
                } => {
                    out.push_str(&format!(
                        "          <Machining Type=\"1002\" IsGenCode=\"2\" Face=\"{}\" Direction=\"{}\" X=\"{}\" Y=\"{}\" Z=\"{}\" Length=\"{}\" Width=\"{}\" MaxDepth=\"{}\" />\r\n",
                        face,
                        direction,
                        fmt_num(*x),
                        fmt_num(*y),
                        fmt_num(*z),
                        fmt_num(*length),
                        fmt_num(*width),
                        fmt_num(*max_depth),
                    ));
                }
                Operation::LamelloCabineo {
                    face,
                    drills,
                    drill_diameter,
                    depth,
                    collar_depth,
                    collar_contour,
                    ..
                } => {
                    // 1. Jeśli Cabineo ma kołnierz pod zaślepkę, najpierw frezujemy płytkie gniazdo kołnierza górnym wrzecionem ATC (Type="3")
                    if let Some(cd) = collar_depth {
                        if *cd > 0.05 && collar_contour.len() >= 3 {
                            write_type3_closed_pocket(&mut out, *face, *cd, collar_contour);
                        }
                    }
                    // 2. Następnie wykonujemy 3 nakładające się wiercenia pionowe (np. 3 × Ø15 mm)
                    for &(dx, dy) in drills {
                        out.push_str(&format!(
                            "          <Machining Type=\"2\" IsGenCode=\"2\" Face=\"{}\" X=\"{}\" Y=\"{}\" Diameter=\"{}\" Depth=\"{}\" />\r\n",
                            face,
                            fmt_num(dx),
                            fmt_num(dy),
                            fmt_num(*drill_diameter),
                            fmt_num(*depth),
                        ));
                    }
                }
                Operation::Groove {
                    face,
                    x,
                    y,
                    z,
                    end_x,
                    end_y,
                    end_z,
                    depth,
                    width,
                    tool_offset,
                    is_rabbet,
                    prefer_saw,
                    ..
                } => {
                    if groove_uses_saw_blade(
                        *face,
                        *y,
                        *end_y,
                        *width,
                        *is_rabbet,
                        *prefer_saw,
                        saw_blade_thickness,
                        max_saw_groove_width,
                    ) {
                        if *is_rabbet {
                            let pass_ys = rabbet_saw_pass_y_coords(
                                *y,
                                *width,
                                panel.width,
                                saw_blade_thickness,
                            );
                            for py in pass_ys {
                                out.push_str(&format!(
                                    "          <Machining Type=\"4\" IsGenCode=\"2\" Face=\"{}\" X=\"{}\" Y=\"{}\" Z=\"{}\" EndX=\"{}\" EndY=\"{}\" EndZ=\"{}\" Depth=\"{}\" Width=\"{}\" ToolOffset=\"中\" />\r\n",
                                    face,
                                    fmt_num(*x),
                                    fmt_num(py),
                                    fmt_num(*z),
                                    fmt_num(*end_x),
                                    fmt_num(py),
                                    fmt_num(*end_z),
                                    fmt_num(*depth),
                                    fmt_num(saw_blade_thickness),
                                ));
                            }
                        } else {
                            out.push_str(&format!(
                                "          <Machining Type=\"4\" IsGenCode=\"2\" Face=\"{}\" X=\"{}\" Y=\"{}\" Z=\"{}\" EndX=\"{}\" EndY=\"{}\" EndZ=\"{}\" Depth=\"{}\" Width=\"{}\" ToolOffset=\"{}\" />\r\n",
                                face,
                                fmt_num(*x),
                                fmt_num(*y),
                                fmt_num(*z),
                                fmt_num(*end_x),
                                fmt_num(*end_y),
                                fmt_num(*end_z),
                                fmt_num(*depth),
                                fmt_num(*width),
                                xml_escape(tool_offset),
                            ));
                        }
                    } else {
                        let passes = plan_operation_passes(
                            op,
                            panel,
                            top_router_dia,
                            bottom_spindle_dia,
                            saw_blade_thickness,
                            max_saw_groove_width,
                        );
                        for pass in &passes {
                            write_type3_mill_pass(&mut out, pass);
                        }
                    }
                }
                Operation::MillPocket { .. } | Operation::ContourCut { .. } => {
                    let passes = plan_operation_passes(
                        op,
                        panel,
                        top_router_dia,
                        bottom_spindle_dia,
                        saw_blade_thickness,
                        max_saw_groove_width,
                    );
                    for pass in &passes {
                        write_type3_mill_pass(&mut out, pass);
                    }
                }
            }
        }
        out.push_str("        </Machines>\r\n");
    }

    // <EdgeGroup> (verified mapping: 1=Bottom, 2=Top, 3=Left, 4=Right)
    out.push_str("        <EdgeGroup X1=\"0\" Y1=\"0\">\r\n");
    out.push_str(&format!(
        "          <Edge Face=\"2\" Thickness=\"{}\" Pre_Milling=\"0\" X=\"0\" Y=\"0\" CentralAngle=\"0\" />\r\n",
        fmt_num(panel.edges.face2_top)
    ));
    out.push_str(&format!(
        "          <Edge Face=\"1\" Thickness=\"{}\" Pre_Milling=\"0\" X=\"0\" Y=\"0\" CentralAngle=\"0\" />\r\n",
        fmt_num(panel.edges.face1_bottom)
    ));
    out.push_str(&format!(
        "          <Edge Face=\"4\" Thickness=\"{}\" Pre_Milling=\"0\" X=\"0\" Y=\"0\" CentralAngle=\"0\" />\r\n",
        fmt_num(panel.edges.face4_right)
    ));
    out.push_str(&format!(
        "          <Edge Face=\"3\" Thickness=\"{}\" Pre_Milling=\"0\" X=\"0\" Y=\"0\" CentralAngle=\"0\" />\r\n",
        fmt_num(panel.edges.face3_left)
    ));
    out.push_str("        </EdgeGroup>\r\n");

    out.push_str("      </Panel>\r\n");
    out.push_str("    </Panels>\r\n");
    out.push_str("  </Project>\r\n");
    out.push_str("</Root>\r\n");
    out
}

/// Zapisuje wyliczone przejście frezowania `Type="3"` (zarówno zamknięte kieszenie `Pocket="1" Closed="1"`,
/// jak i otwarte pojedyncze linie wręgów oraz dwuwrzecionowe podcięcia konturu `Pocket="0" Closed="0"`).
fn write_type3_mill_pass(out: &mut String, pass: &MillPass) {
    let verts = &pass.scx_vertices;
    if verts.len() < 2 {
        return;
    }
    let p0 = verts[0];
    let pocket_str = if pass.pocket { "1" } else { "0" };
    let closed_str = if pass.closed { "1" } else { "0" };
    out.push_str(&format!(
        "          <Machining Type=\"3\" IsGenCode=\"2\" Face=\"{}\" X=\"{}\" Y=\"{}\" Depth=\"{}\" Diameter=\"0\" ToolOffset=\"{}\" DeepOffset=\"0\" Pocket=\"{}\" Closed=\"{}\">\r\n",
        pass.face,
        fmt_num(p0.x),
        fmt_num(p0.y),
        fmt_num(pass.depth),
        xml_escape(pass.scx_tool_offset),
        pocket_str,
        closed_str,
    ));
    out.push_str(
        "            <MillPreDefinedRectangle Length=\"0\" Width=\"0\" X=\"0\" Y=\"0\" Z=\"0\" Radius=\"0\" CornerBotLeft=\"0\" CornerBotRight=\"0\" CornerTopLeft=\"0\" CornerTopRight=\"0\" />\r\n",
    );
    out.push_str("            <Lines>\r\n");
    let n = verts.len();
    let seg_count = if pass.closed { n } else { n - 1 };
    for i in 0..seg_count {
        let cur = verts[i];
        let next = verts[(i + 1) % n];
        // W SyntecCad.config `MillAngle = Angle%Reverse%`, więc łuk CCW (+theta w układzie X,Y) zapisujemy jako `-theta` (np. -90 dla ćwiartki koła).
        let angle_deg = if cur.bulge.abs() < 1e-6 {
            0.0
        } else {
            -(4.0 * cur.bulge.atan()).to_degrees()
        };
        out.push_str(&format!(
            "              <Line LineID=\"{}\" EndX=\"{}\" EndY=\"{}\" Angle=\"{}\" />\r\n",
            i,
            fmt_num(next.x),
            fmt_num(next.y),
            fmt_num(angle_deg),
        ));
    }
    out.push_str("            </Lines>\r\n");
    out.push_str("          </Machining>\r\n");
}

/// Zapisuje zamkniętą kieszeń `Type="3"` (używaną np. dla kołnierza złączki Lamello Cabineo).
fn write_type3_closed_pocket(out: &mut String, face: u8, depth: f64, contour: &[Point2]) {
    let pass = MillPass {
        face,
        depth,
        cutter_dia: 12.0,
        pocket: true,
        closed: true,
        scx_tool_offset: "Undefined",
        scx_vertices: contour.to_vec(),
        centerline_pts: Vec::new(),
        label: String::new(),
    };
    write_type3_mill_pass(out, &pass);
}
