# Reguły silnika rozkroju ILS (`cix_planner.rs`) — dokument roboczy

Dokument zbiera zaobserwowane na realnych arkuszach luki w algorytmie i precyzyjne reguły do wdrożenia w silniku optymalizacji kolejności cięcia i punktów wejścia (`State-Aware Multi-Start ILS`).

---

## R1. Prawdziwe podparcie krawędzi vs wąski pasek odpadu przy brzegu płyty

**Zaobserwowany błąd:**
* Formatka `#10` (zdjęcie 1) oraz `#9` (zdjęcie 2) dostały punkt wejścia (`START_POINT`) na **górnej krawędzi** (od strony zewnętrznego brzegu płyty), mimo że od dołu przylegała do nich wielka, niewycięta formatka (`#11` / `#13`).

**Przyczyna:**
* Między górną krawędzią formatki a krawędzią arkusza został wąski pasek odpadu (~20–30 mm). Próbka podparcia (`kerf + 4 mm`) wpadała w ten pusty pasek odpadu i — ponieważ nie było tam wyciętej formatki — dostawała ocenę `1.0` (taką samą jak styk z pełną płytą na dole). Przy remisie `1.0 == 1.0` wygrywał wyższy indeks krawędzi (górna).

**Docelowa reguła R1:**
Rozróżnić **4 poziomy podparcia próbki** zamiast 3:
1. **`1.00`** — próbka trafia w **niewyciętą formatkę** (realna, ciężka masa trzymana przez podciśnienie; dodatkowy bonus jeśli to duża kotwica).
2. **`0.70`** — próbka trafia w **szeroki, pełny odpad** wewnątrz płyty (gdzie do krawędzi arkusza jest daleko, np. `>= 80 mm`, i za nią jest dalszy lity materiał).
3. **`0.25`** — próbka trafia w **brzeg arkusza lub wąski pasek odpadu brzegowego** (odległość od krawędzi arkusza `< 60–80 mm`, np. `trim_mm` + wąski pasek między formatką a brzegiem stołu, gdzie nie ma już żadnej formatki za tą krawędzią).
4. **`0.00`** — próbka trafia w **dziurę** po już wyciętej formatce.

**Efekt:** Formatka leżąca przy krawędzi płyty **zawsze** wybierze wejście od strony wnętrza arkusza / sąsiedniej niewyciętej formatki zamiast od zewnętrznego brzegu płyty.

---

## R2. Ciągłość pasa i brak bezsensownych skoków po arkuszu

**Zaobserwowany błąd:**
* Na zdjęciu 2 w prawym pasie drobnicy algorytm wyciął `#1` i `#2` na samym dole, po czym **przeskoczył przez całą wysokość płyty (ok. 2 m)** na samą górę do `#3`, a następnie ciął z powrotem w dół (`#4 → #5 → #6 → #7 → #8`), kończąc tuż nad `#2`.

**Przyczyna:**
* Brak premii za spójność przestrzenną / ciągłość kierunku w obrębie jednego pasa (klastra drobnicy) oraz zbyt niska kara za długi skok jałowy w stosunku do lokalnych minimów ILS.

**Docelowa reguła R2:**
1. **Ciągłość sąsiedztwa (locality / strip continuity):**
   * Jeśli w pobliżu aktualnie wyciętej formatki (w tym samym pasie/kolumnie) są jeszcze niewycięte formatki tej samej grupy ryzyka (np. drobnica/średnie) o porównywalnym bezpieczeństwie podparcia, należy kontynuować pas po kolei (w górę albo w dół), bez przeskakiwania na przeciwny koniec płyty.
2. **Kara za „skok nad pasem”:**
   * Dodatkowa nieliniowa kara za długie przeloty jałowe (`travel > 700 mm`), gdy w zasięgu `< 400 mm` nadal czekają bezpieczne formatki tej samej klasy.
3. **Lepsze starty i ruchy sąsiedztwa:**
   * Dodać w Multi-Start warianty kierunkowe pasów w obie strony (np. pas prawy od dołu do góry ORAZ od góry do dołu) i pozwolić ILS na przenoszenie całych bloków (`Or-opt`: przesunięcie spójnego fragmentu 2–3 formatek naraz, nie tylko pojedynczej formatki).

---

## R3. Dynamiczne „uwolnienie kotwicy” (Active vs Released Anchor)

**Zaobserwowany błąd:**
* Na zdjęciu 2 formatka `#14` jest duża („kotwica”), więc silnik sztywno odłożył ją na sam koniec (`#14`). Tymczasem po wycięciu prawego pasa (`#1..#8`) do `#14` **nie przylegają już żadne małe formatki ani cokoły** (po lewej ma wyłącznie duże formatki `#10..#13`), a frez i tak jedzie dokładnie nad nią z `#8` do `#9`.

**Przyczyna:**
* Obecna kara za przedwczesne wycięcie kotwicy (`pen_anchor_early`) zależy wyłącznie od numeru kroku `k / n` — nie sprawdza, **czy ta konkretna kotwica nadal kogokolwiek podpiera**.

**Docelowa reguła R3:**
1. **Kotwica aktywna (chroniona):**
   * Duża formatka ma pełną karę za wczesne wycięcie **tylko wtedy**, gdy w bieżącym stanie płyty nadal istnieje niewycięta drobnica (`Small`), cokół (`Plinth`) lub sąsiadująca bezpośrednio formatka średnia (`Medium`), której podparcie zależy od tej kotwicy (bezpośredni sąsiad w promieniu np. `kerf + 30 mm`, albo ogólniej: pozostała drobnica na arkuszu).
2. **Kotwica uwolniona (Released Anchor):**
   * Gdy wszystkie sąsiadujące z kotwicą małe/średnie formatki i cokoły są już wycięte (zostają wokół niej wyłącznie inne duże kotwice lub puste przestrzenie), jej kara za wczesne wycięcie spada do `0` (lub małego ułamka).
   * Dzięki temu, jeśli kotwica leży **po drodze** (np. między `#8` a `#9`), ILS może ją bezpiecznie wyciąć od razu bez dodatkowego powrotu przez cały arkusz.

---

## R4. Wybór najbliższej krawędzi wejścia dla dużych kotwic i ostatniej formatki

**Zaobserwowany błąd:**
* Na arkuszu z dwoma cokołami (`#1`, `#2`) i czterema dużymi płytami (`#3..#6`), po zakończeniu `#5` frez stał dosłownie 12 mm od środka prawej krawędzi `#6`. Mimo to silnik wybrał wejście na **górnym boku** `#6`, robiąc zbędny przejazd jałowy ~1.1 m.

**Przyczyna:**
* `compute_lead_in()` wybierało krawędź wyłącznie po maksymalnym `support` (bez brania pod uwagę odległości od poprzedniej pozycji freza `prev_pos`), nawet dla ogromnych formatek (`Anchor`) i dla ostatniej formatki na arkuszu, gdzie wokół nie ma już żadnego niewyciętego sąsiada.

**Docelowa reguła R4:**
1. **Dla dużej kotwicy (`Anchor`) oraz dla ostatniej formatki na arkuszu (`k == n - 1`):**
   * Formatka i tak ma bardzo dużą powierzchnię podciśnienia (albo jest ostatnim elementem na stole), więc strona wejścia nie ma znaczenia dla bezpieczeństwa trzymania.
   * Przy wyborze krawędzi wejścia (lub jako główny tie-breaker przy zbliżonym podparciu `|s_a - s_b| < 0.25`) wybieramy krawędź, której punkt wejścia jest **najbliżej aktualnej pozycji freza (`prev_pos`)** — minimalizując jałowy dojazd.
2. **Dodatkowy warunek dla bardzo dużych płyt (`Anchor`):**
   * Jeśli z prawej/lewej jest już pusto (jak między `#5` a `#6`), wejście na prawej krawędzi `#6` oznacza przejazd `kerf_mm` (~12 mm) zamiast 1000+ mm na przeciwny bok.

---

## R5. Zakaz „dziurawienia środka płyty” — cięcie falą od zewnątrz do wnętrza (Peel-from-Outside)

**Zaobserwowany błąd:**
* Na zdjęciu 1 malutka formatka `#1` leży głęboko w środku arkusza, otoczona ze wszystkich stron wielkimi płytami (`#14`, `#12`, `#13`, `#11`). Silnik wyciął ją jako pierwszą tylko dlatego, że miała klasę `Small`.
* Na zdjęciu 2 (wzorzec operatora) ta sama formatka została przesunięta aż na `#13` (przedostatnia), z wejściem skierowanym w stronę sąsiedniej kotwicy `#14`.

**Dlaczego to ważne w praktyce:**
1. Wycinanie dziury w środku pełnego arkusza na samym początku osłabia sztywność i szczelność podciśnienia w centrum płyty.
2. Cięcie falą od zewnętrznych brzegów w głąb płyty sprawia, że mała formatka w środku i tak jest bezpiecznie trzymana aż do momentu, gdy front cięcia do niej dotrze (i zostaje wycięta tuż przed swoją sąsiednią kotwicą).
3. W praktyce warsztatowej brak dziury w środku na wczesnym etapie zostawia jeszcze pole manewru przy ewentualnej korekcie wymiaru formatki w trakcie pracy.

**Docelowa reguła R5:**
* **Kara za wycinanie formatki „zamkniętej w środku” (Internal Hole Penalty):** jeśli formatka nie przylega ani do zewnętrznego brzegu arkusza, ani do żadnej już wyciętej formatki (czyli ze wszystkich 4 stron ma jeszcze niewycięty materiał), dostaje wysoką karę za rozpoczęcie cięcia w środku płyty.
* Małe formatki wewnątrz płyty są „odblokowywane” dopiero wtedy, gdy front cięcia odsłoni przynajmniej jedną z ich krawędzi — ale nadal **zanim** zostanie wycięta ich ostatnia sąsiednia kotwica (`#13` przed `#14`).

---

## R6. Kierunek pasa w stronę kotwicy + zakaz wejścia od brzegu płyty dla małych formatek

**Zaobserwowany błąd:**
* Na zdjęciu 1 malutka formatka `#2` w prawym górnym rogu dostała wejście od **górnego brzegu płyty** zamiast od dołu (gdzie przylegała do `#3`).
* Pas środkowo-prawy (`#5 → #6 → #7` na zdjęciu 1) był cięty **od dołu w górę** (od środka w stronę zewnętrznego brzegu), odcinając się najpierw od dolnej kotwicy `#13`. Na zdjęciu 2 operator odwrócił kolejność na **`#4 → #5 → #6` (od góry w dół, w stronę dolnej kotwicy `#12`)** z wejściem na **dolnej** krawędzi każdej formatki.

**Docelowa reguła R6:**
1. **Silna kara za wejście od brzegu płyty dla drobnicy i pierwszych formatek:** mała formatka przy krawędzi arkusza (`#1` na zdj. 2) **nie może** mieć wejścia na krawędzi skierowanej na zewnątrz stołu, jeśli ma choć jedną krawędź od strony wnętrza płyty / sąsiedniej formatki.
2. **Kierunek pasa w stronę kotwicy (Anchor-Directed Strip):**
   * Jeśli pas formatek leży między wolnym brzegiem arkusza a dużą formatką kotwiczącą (`#12` na zdj. 2), pas powinien być cięty **od brzegu arkusza w stronę kotwicy** (`#4 → #5 → #6`).
   * Dzięki temu każda kolejna formatka w pasie wchodzi od strony następnej niewyciętej formatki, a ostatnia (`#6`) trzyma się bezpośrednio dużej kotwicy `#12`.

---

## R7. Unikanie wejścia od brzegu płyty również dla dużych kotwic (jeśli obok stoi inna kotwica)

**Zaobserwowany błąd:**
* Na zdjęciu 1 pionowa kotwica `#12` (na zdjęciu 2 jako `#11`) dostała wejście na górnym wąskim boku przy samym brzegu arkusza. Na zdjęciu 2 operator przeniósł jej wejście na **dolny wąski bok — bezpośrednio przy drugiej niewyciętej kotwicy `#12`**.

**Docelowa reguła R7 (uzupełnienie R1 i R4):**
* Dla dużej kotwicy (`Anchor`), która styka się zarówno z brzegiem arkusza, jak i z inną niewyciętą kotwicą, unikamy wejścia od samego brzegu stołu — preferujemy krawędź przylegającą do **innej niewyciętej kotwicy** (łącząc to z R4, czyli bliskością kolejnej/poprzedniej operacji).

---

## R8. Serpentyna rzędowa/kolumnowa w stronę kotwicy + zbieranie drobnicy „po drodze”

**Zaobserwowany błąd:**
* Na arkuszu z formatkami ułożonymi w ~4 poziome rzędy (nad dolną kotwicą `#16` i cokołem `#1`), obecny silnik skakał chaotycznie po całej płycie (`#2 → #3 → #4 → #5 → #6` w środku i u góry) i dał wejścia od górnego brzegu (błąd R1).
* Wzorzec operatora (zdjęcie 2) układa się idealnie czysto:
  1. `#1` — dolny cokół (wejście 100 mm od rogu, trzyma się `#16`).
  2. **Rząd 1 (od górnego brzegu, L→P):** `#2 → #3 → #4 → #5 → #6`, wszystkie z wejściem od **dołu** (trzymają się rzędu 2).
  3. **Rząd 2 (serpentyna P→L):** `#7 → #8 → #9 → #10 → #11` — kierunek w rzędzie odwrócony (bo w rzędzie po X formatki trzymają się kolejnego rzędu po Y, więc kierunek L→P vs P→L nie ma wpływu na podparcie, a kasuje pusty powrót!). Mała formatka `#8` leżąca przy `#7` została zebrana **od razu po drodze**, zanim frez odjechał w lewo, bo jej lokalną kotwicą jest `#14` z rzędu 3.
  4. **Rząd 3 (serpentyna L→P):** `#12 → #13 → #14` — wejście od dołu (trzymają się `#16` i `#15`).
  5. **Rząd 4:** `#15` (wejście od lewej, trzyma się `#16`) → na koniec `#16` (wejście na prawym boku, 12 mm od `#15` — zgodnie z R4).

**Docelowa reguła R8:**
1. **Serpentyna rzędowa/pasowa od wolnego brzegu w stronę głównej kotwicy:**
   * Dodać w Multi-Start dedykowane strategie **serpentynowe zorientowane na stronę głównej kotwicy** (np. jeśli główna kotwica leży na dole → rzędy od góry w dół serpentyną; jeśli po lewej → kolumny od prawej do lewej serpentyną; itp. — we wszystkich 4 kierunkach).
   * Rzędy/kolumny grupowane adaptacyjnie (po nakładaniu się przedziałów Y lub X formatek, nie sztywno co 420 mm).
2. **Lokalna kotwica małego elementu (doprecyzowanie R3):**
   * Dla każdego małego elementu (`Small`) wyznaczamy jego **lokalną kotwicę** (największego bezpośredniego sąsiada — nawet klasy `Medium`, np. `#14` dla `#8`).
   * Twarda kara za wycięcie lokalnej kotwicy **przed** jej małym elementem (`pos(anchor) < pos(small)`). Nie muszą być bezpośrednio po sobie (`#8` i `#14`), byle mały element był wcześniej — a dzięki niskiemu kosztowi przejazdu ILS naturalnie zbierze `#8` po drodze obok `#7`.

---

## R9. Arkusze bez dużych kotwic, równoległe cokoły i mała formatka przy cokole

**Zaobserwowany błąd (zdjęcie przed vs po):**
* Arkusz bez ani jednej dużej kotwicy (`Anchor`) — same średnie formatki, 3 cokoły (`#1`, `#2`, `#4`) i 3 małe elementy (`#3`, `#9`, `#20`).
* Obecny silnik wyciął `#3, #4, #5` w środku arkusza, rozcinając płytę na dwie wyspy i zostawiając cokół `#16` dopiero na środku kolejki.
* Wzorzec operatora (zdjęcie 2):
  1. **Najpierw zewnętrzne cokoły od brzegu:** `#1` (zewnętrzny dolny) → `#2` (wewnętrzny dolny równoległy) → `#3` (mała w prawym dolnym rogu, wejście w cokół `#4`) → `#4` (prawy pionowy cokół, wejście w kolumnę `#5..#8`).
  2. **Potem czyste kolumny od prawej do lewej** (jednolity front cięcia, bez dzielenia płyty na wyspy):
     * `#5 → #6 → #7 → #8` (wejścia po **lewej**, w stronę niewyciętej reszty płyty),
     * `#9 → #10 → #11 → #12 → #13` (w dół kolumny, wejścia od **dołu** w `#13`, a `#13` po **lewej** w `#19`),
     * `#14 → #15 → #16` (w dół w `#19`),
     * `#17 → #18 → #19` (w dół w `#19`, a `#19` po **lewej** w `#23`),
     * `#20 → #21 → #22 → #23` (ostatnia kolumna po lewej, z `#23` na końcu).

**Docelowa reguła R9:**
1. **Równoległe cokoły przy brzegu:** zawsze w kolejności od **zewnętrznego** (`#1`) do **wewnętrznego** (`#2`), oba z wejściem od strony wnętrza płyty.
2. **Mały element przy zewnętrznym boku cokołu:** wycinany **przed** tym cokołem (`#3` przed `#4`), z wejściem w stronę cokołu (cokół pełni rolę lokalnej kotwicy dla `#3` — spójne z R8).
3. **Kierunek frontu wynika ze strony już otwartej (np. po cokołach):**
   * Nie narzucamy na sztywno kierunku „zawsze od prawej do lewej” — front cięcia **kontynuuje się ze strony, którą właśnie otworzyły wcześniejsze cięcia** (np. tu cokół `#4` otworzył prawą stronę → idziemy kolumnami od prawej do lewej `#5..#23`; gdyby cokół był po lewej → startujemy od lewej i idziemy w prawo; gdyby otwarta była góra → rzędy od góry w dół).
   * Dzięki temu unikamy pustego przelotu na drugi koniec arkusza i utrzymujemy jeden spójny front bez rozcinania płyty na wyspy.

---

## R10. Cokoły / listwy brzegowe sortowane od najdłuższej do najkrótszej

**Zaobserwowany błąd (zdjęcia 5 i 6):**
* Na arkuszu z kilkoma listwami/cokołami różnej długości (`2700×100`, `1800×100`, `764×100`), silnik zaczynał od krótkich górnych trawersów (`#1`, `#2`), potem pionowej listwy `#3`, a dopiero na końcu ciął dwa najdłuższe dolne cokoły (`#4`, `#5`).
* Wzorzec operatora (zdjęcie 6): najpierw **najdłuższe cokoły przy brzegu (`#1`, `#2` — 2700 mm, zewnętrzny przed wewnętrznym)** → potem średni **`#3` (1800 mm)** → potem krótsze **`#4`, `#5` (764 mm)**. Cokół w środku płyty (`#21`) czeka zgodnie z R5, aż dotrze do niego front cięcia.

**Docelowa reguła R10:**
* Cokoły/listwy brzegowe (`Plinth` dotykające krawędzi arkusza) są wycinane w kolejności **od najdłuższej do najkrótszej** (`max(w, h)` malejąco); dla równoległych listew o zbliżonej długości (`|ΔL| < 150 mm`) — od najbardziej zewnętrznej do wewnętrznej.
* Dodatkowa kara w funkcji celu za wycinanie krótszego cokołu brzegowego, gdy dłuższy cokół brzegowy nadal nie został wycięty.

---

## R11. Progresywna (kwadratowa) kara za odległość od obecnej pozycji freza

**Zaobserwowany błąd (zdjęcia 1–2, 3–4, 5–6):**
* W pasie małych formatek (`#5–#8` na zdj. 1) oraz na dużych arkuszach (`zdj. 3`, `zdj. 5`) silnik wciąż potrafił robić długie, zbędne skoki przez pół/cały arkusz (np. `4 → 5 (dół) → 6 (sam dół) → 7 (góra)` albo z prawego dołu na lewy środek).

**Przyczyna:**
* Liniowa kara za dojazd (`0.010 / mm`) była zbyt płaska — skok o `1200 mm` kosztował tylko `12 pkt`, co łatwo przegrywało z drobną różnicą podparcia.

**Docelowa reguła R11:**
* **Progresywna (kwadratowa) kara za odległość:**
  * Krótki ruch sąsiedni (`dist <= 380 mm`): niski koszt liniowy (`0.008 * dist`).
  * Dłuższy przelot (`dist > 380 mm`): narastająca kwadratowo kara `14.0 * ((dist - 380) / 500)^2 * w_travel`, dzięki czemu każda formatka leżąca dalej od obecnego końca ścieżki jest coraz silniej karana, a ILS naturalnie bierze kolejną bezpieczną formatkę **w pobliżu**.

---

## R12. Konstrukcja startowa „Fala od frontu” (Nearest-Front Peeling)

**Wzorzec z arkuszy 4 i 6:**
* Po wycięciu cokołów brzegowych (R10) front cięcia idzie płynnie **z miejsca zakończenia ostatniego cokołu** — w każdym kroku wybierając spośród dostępnych na froncie formatek (dotykających brzegu płyty lub już wyciętego sąsiada, z priorytetem dla drobnicy i bez łamania lokalnych kotwic) formatkę **najbliższą aktualnej pozycji freza**.
* Dodać ten konstruktor do puli Multi-Start w `cix_planner.rs`.

---

## Kolejne przypadki do sprawdzenia (miejsce na R13...)
* [ ] Układy z długimi cokołami (`2700×100`) ułożonymi obok siebie (dwa cokoły równolegle).
* [ ] Formatki w otworach ram (`inside_frame` — zawsze przed ramą zewnętrzną!).
* [ ] Formatki ukośne / nieprostokątne (trapezy, poddasza, łuki).
* [ ] Arkusze z dużą ilością drobnicy rozłożonej na całej płycie.
* [ ] Pozycja `HOME` na stole maszyny (`(0,0)` lewy dolny vs `(LPX, 0)` prawy dolny).
