//! L'open space vu de dessus, en 2D isométrique.
//!
//! Tout est dessiné avec des formes simples (losanges, blocs, cercles) :
//! aucune image à charger. Chaque agent a son bureau dans la zone de son
//! équipe ; il y travaille quand c'est son tour, attend à la machine à café
//! quand du travail l'attend mais que la carte graphique est prise par un
//! autre, et reste assis, en retrait, quand il n'a rien à faire.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, FontId, Pos2, Rect, Shape, Stroke, pos2, vec2};
use orchestratix_core::Role;
use orchestratix_store::Busy;
use orchestratix_view::{AgentState, Snapshot};

use crate::style;

/// Taille du sol, en dalles.
const FLOOR: (f32, f32) = (12.0, 10.0);
/// Hauteur des murs (unités de dalle × 32 px).
const WALL: f32 = 2.2;
/// Durée d'un trajet entre le bureau et la machine à café.
const WALK: Duration = Duration::from_millis(1600);

/// Position sur le sol, en dalles (i vers la droite, j vers la gauche).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Tile {
    i: f32,
    j: f32,
}

const fn tile(i: f32, j: f32) -> Tile {
    Tile { i, j }
}

/// Bureau (coin du meuble) et siège de chaque agent.
fn desk(role: Role) -> (Tile, Tile) {
    let (i, j) = match role {
        Role::ProjectManager => (1.2, 1.4),
        Role::Architect => (2.9, 1.4),
        Role::GameDesigner => (8.6, 4.2),
        Role::DevLead => (4.6, 1.4),
        Role::Developer => (6.6, 1.4),
        Role::Reviewer => (4.6, 3.6),
        Role::DevTester => (6.6, 3.6),
        Role::TestLead => (1.2, 4.2),
        Role::Tester => (3.4, 4.6),
        Role::QualityManager => (4.6, 6.4),
        Role::ReleaseManager => (6.6, 6.4),
    };
    (tile(i, j), tile(i + 0.7, j + 1.2))
}

/// Places autour de la machine à café.
const COFFEE: [Tile; 9] = [
    tile(1.4, 7.6),
    tile(2.4, 7.9),
    tile(2.9, 8.8),
    tile(1.0, 8.2),
    tile(3.4, 7.6),
    tile(2.0, 9.3),
    tile(3.6, 9.2),
    tile(0.9, 7.2),
    tile(2.7, 7.0),
];

/// Salle GPU : la baie de la carte graphique.
const RACK: Tile = tile(10.2, 0.3);

/// Où se tient un agent.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Spot {
    Desk,
    Coffee(usize),
}

struct Walk {
    from: Tile,
    to: Tile,
    start: Instant,
}

/// État de l'open space entre deux images : les trajets en cours.
#[derive(Default)]
pub struct Office {
    walks: HashMap<Role, Walk>,
    targets: HashMap<Role, Tile>,
}

/// Projection isométrique d'une scène dans un rectangle de l'écran.
struct View {
    origin: Pos2,
    scale: f32,
}

impl View {
    fn fit(rect: Rect) -> Self {
        // Boîte de la scène en unités (dalle = 2 × 1, mur compris).
        let (w, d) = FLOOR;
        let left = -d;
        let right = w;
        let top = -WALL;
        let bottom = (w + d) / 2.0;
        let scale = (rect.width() / (right - left)).min(rect.height() / (bottom - top)) * 0.96;
        let size = vec2((right - left) * scale, (bottom - top) * scale);
        let corner = rect.center() - size / 2.0;
        Self {
            origin: corner + vec2(-left * scale, -top * scale),
            scale,
        }
    }

    /// Point du sol (i, j) à la hauteur z (en dalles).
    fn at(&self, i: f32, j: f32, z: f32) -> Pos2 {
        self.origin + vec2((i - j) * self.scale, ((i + j) / 2.0 - z) * self.scale)
    }

    fn tile(&self, t: Tile, z: f32) -> Pos2 {
        self.at(t.i, t.j, z)
    }
}

fn shade(c: Color32, f: f32) -> Color32 {
    let m = |v: u8| (f32::from(v) * f).clamp(0.0, 255.0) as u8;
    Color32::from_rgb(m(c.r()), m(c.g()), m(c.b()))
}

/// Ce qui est dessiné, trié par profondeur (de l'arrière vers l'avant).
struct Layer {
    depth: f32,
    shapes: Vec<Shape>,
}

/// Bloc posé au sol : (i, j) coin arrière, (w, d) emprise, h hauteur.
#[allow(clippy::too_many_arguments)]
fn block(v: &View, i: f32, j: f32, w: f32, d: f32, z: f32, h: f32, color: Color32) -> Layer {
    let top = |a: f32, b: f32| v.at(a, b, z + h);
    let low = |a: f32, b: f32| v.at(a, b, z);
    let shapes = vec![
        Shape::convex_polygon(
            vec![
                top(i, j + d),
                top(i + w, j + d),
                low(i + w, j + d),
                low(i, j + d),
            ],
            shade(color, 0.72),
            Stroke::NONE,
        ),
        Shape::convex_polygon(
            vec![
                top(i + w, j),
                top(i + w, j + d),
                low(i + w, j + d),
                low(i + w, j),
            ],
            shade(color, 0.86),
            Stroke::NONE,
        ),
        Shape::convex_polygon(
            vec![top(i, j), top(i + w, j), top(i + w, j + d), top(i, j + d)],
            color,
            Stroke::NONE,
        ),
    ];
    Layer {
        depth: i + j + w + d,
        shapes,
    }
}

fn person(v: &View, at: Tile, color: Color32, dim: bool, selected: bool) -> Layer {
    let s = v.scale / 28.0;
    let p = v.tile(at, 0.0);
    let body = if dim { shade(color, 0.6) } else { color };
    let mut shapes = vec![Shape::ellipse_filled(
        p,
        vec2(9.0 * s, 4.5 * s),
        Color32::from_black_alpha(40),
    )];
    if selected {
        shapes.push(Shape::ellipse_stroke(
            p,
            vec2(16.0 * s, 8.0 * s),
            Stroke::new(2.5 * s, color),
        ));
    }
    shapes.push(Shape::rect_filled(
        Rect::from_min_size(p + vec2(-7.0 * s, -24.0 * s), vec2(14.0 * s, 22.0 * s)),
        6.0 * s,
        body,
    ));
    let head = p + vec2(0.0, -31.0 * s);
    shapes.push(Shape::circle_filled(
        head,
        8.0 * s,
        Color32::from_rgb(0xf1, 0xc9, 0xa5),
    ));
    // Cheveux : une demi-lune sur le haut de la tête.
    let hair: Vec<Pos2> = (0..=12)
        .map(|k| {
            let a = std::f32::consts::PI * (1.0 + k as f32 / 12.0);
            head + vec2(a.cos(), a.sin()) * 8.2 * s
        })
        .collect();
    shapes.push(Shape::convex_polygon(
        hair,
        Color32::from_rgb(0x4a, 0x3a, 0x2e),
        Stroke::NONE,
    ));
    Layer {
        depth: at.i + at.j + 0.5,
        shapes,
    }
}

fn bubble(painter: &egui::Painter, v: &View, at: Tile, lines: &[String], accent: Color32) {
    let s = (v.scale / 28.0).clamp(0.6, 1.4);
    let tip = v.tile(at, 1.75);
    let font = FontId::proportional(11.5 * s);
    let text = lines.join("\n");
    let galley = painter.layout(text, font, Color32::from_rgb(0x1f, 0x29, 0x33), 220.0 * s);
    let pad = vec2(8.0, 5.0) * s;
    let size = galley.size() + pad * 2.0;
    let rect = Rect::from_min_size(tip - vec2(size.x / 2.0, size.y + 7.0 * s), size);
    painter.add(Shape::convex_polygon(
        vec![
            tip,
            tip + vec2(-6.0 * s, -8.0 * s),
            tip + vec2(6.0 * s, -8.0 * s),
        ],
        Color32::WHITE,
        Stroke::NONE,
    ));
    painter.rect(
        rect,
        7.0 * s,
        Color32::WHITE,
        Stroke::new(1.5, accent),
        egui::StrokeKind::Inside,
    );
    painter.galley(rect.min + pad, galley, Color32::BLACK);
}

impl Office {
    /// Dessine l'open space dans la place disponible ; renvoie le poste de
    /// l'agent cliqué, et vrai si une animation est en cours (la fenêtre
    /// redessine alors plus souvent).
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        snap: &Snapshot,
        selected: Role,
    ) -> (Option<Role>, bool) {
        let (response, painter) = ui.allocate_painter(ui.available_size(), egui::Sense::click());
        let v = View::fit(response.rect);
        let now = Instant::now();

        // Où chacun doit être.
        let mut coffee = 0;
        let mut spots: Vec<(Role, Spot)> = Vec::new();
        for a in &snap.agents {
            let spot = match a.state {
                AgentState::Waiting(_) => {
                    coffee += 1;
                    Spot::Coffee((coffee - 1) % COFFEE.len())
                }
                _ => Spot::Desk,
            };
            spots.push((a.role, spot));
        }
        let mut moving = false;
        let mut positions: HashMap<Role, Tile> = HashMap::new();
        for (role, spot) in &spots {
            let target = match spot {
                Spot::Desk => desk(*role).1,
                Spot::Coffee(k) => COFFEE[*k],
            };
            let current = self.position(*role, now).unwrap_or(target);
            if self.targets.get(role) != Some(&target) {
                if self.targets.contains_key(role) {
                    self.walks.insert(
                        *role,
                        Walk {
                            from: current,
                            to: target,
                            start: now,
                        },
                    );
                }
                self.targets.insert(*role, target);
            }
            let pos = self.position(*role, now).unwrap_or(target);
            if self.walks.contains_key(role) {
                moving = true;
            }
            positions.insert(*role, pos);
        }
        self.walks.retain(|_, w| now.duration_since(w.start) < WALK);

        // Sol, murs et zones.
        let floor_a = Color32::from_rgb(0xe9, 0xdc, 0xc4);
        let floor_b = Color32::from_rgb(0xe2, 0xd3, 0xb8);
        for i in 0..FLOOR.0 as i32 {
            for j in 0..FLOOR.1 as i32 {
                let (fi, fj) = (i as f32, j as f32);
                let even = (i + j) % 2 == 0;
                let color = if i >= 9 && j <= 2 {
                    if even {
                        Color32::from_rgb(0xc9, 0xd3, 0xdc)
                    } else {
                        Color32::from_rgb(0xbf, 0xca, 0xd4)
                    }
                } else if i <= 3 && j >= 7 {
                    if even {
                        Color32::from_rgb(0xe8, 0xcf, 0xc0)
                    } else {
                        Color32::from_rgb(0xe0, 0xc4, 0xb3)
                    }
                } else if even {
                    floor_a
                } else {
                    floor_b
                };
                painter.add(Shape::convex_polygon(
                    vec![
                        v.at(fi, fj, 0.0),
                        v.at(fi + 1.0, fj, 0.0),
                        v.at(fi + 1.0, fj + 1.0, 0.0),
                        v.at(fi, fj + 1.0, 0.0),
                    ],
                    color,
                    Stroke::new(0.6, Color32::from_rgb(0xd6, 0xc6, 0xa8)),
                ));
            }
        }
        let (w, d) = FLOOR;
        painter.add(Shape::convex_polygon(
            vec![
                v.at(0.0, 0.0, 0.0),
                v.at(w, 0.0, 0.0),
                v.at(w, 0.0, WALL),
                v.at(0.0, 0.0, WALL),
            ],
            Color32::from_rgb(0xb9, 0xc4, 0xcf),
            Stroke::NONE,
        ));
        painter.add(Shape::convex_polygon(
            vec![
                v.at(0.0, 0.0, 0.0),
                v.at(0.0, d, 0.0),
                v.at(0.0, d, WALL),
                v.at(0.0, 0.0, WALL),
            ],
            Color32::from_rgb(0xa7, 0xb3, 0xbf),
            Stroke::NONE,
        ));
        // Tableau blanc du chef de projet (le cahier des charges).
        painter.add(Shape::convex_polygon(
            vec![
                v.at(0.6, 0.0, 1.6),
                v.at(3.4, 0.0, 1.6),
                v.at(3.4, 0.0, 0.75),
                v.at(0.6, 0.0, 0.75),
            ],
            Color32::from_rgb(0xfb, 0xfb, 0xf8),
            Stroke::new(1.0, Color32::from_rgb(0x6b, 0x77, 0x85)),
        ));
        let label_font = FontId::proportional((v.scale * 0.36).clamp(8.0, 13.0));
        // Décoration des murs : affiches de motivation et horloge.
        let poster_font = FontId::proportional((v.scale * 0.2).clamp(6.0, 10.0));
        for d in &DECOR {
            decoration(&painter, &v, d, &poster_font);
        }

        // Meubles et personnes, de l'arrière vers l'avant.
        let mut layers: Vec<Layer> = Vec::new();
        for role in Role::ALL {
            let (t, _) = desk(role);
            layers.push(block(
                &v,
                t.i,
                t.j,
                1.4,
                0.8,
                0.0,
                0.45,
                Color32::from_rgb(0x9c, 0x7a, 0x54),
            ));
            layers.push(block(
                &v,
                t.i + 0.5,
                t.j + 0.15,
                0.4,
                0.1,
                0.45,
                0.38,
                Color32::from_rgb(0x2f, 0x3a, 0x46),
            ));
        }
        layers.push(block(
            &v,
            RACK.i,
            RACK.j,
            1.2,
            0.8,
            0.0,
            2.4,
            Color32::from_rgb(0x33, 0x41, 0x55),
        ));
        // Machine à café et sa table.
        layers.push(block(
            &v,
            0.2,
            8.6,
            0.8,
            1.0,
            0.0,
            1.05,
            Color32::from_rgb(0x7f, 0x1d, 0x1d),
        ));
        layers.push(block(
            &v,
            1.6,
            8.4,
            0.8,
            0.8,
            0.0,
            0.55,
            Color32::from_rgb(0x9c, 0x7a, 0x54),
        ));
        for (i, j) in [(11.2, 9.2), (3.6, 0.3), (8.6, 9.2)] {
            layers.push(block(
                &v,
                i,
                j,
                0.4,
                0.4,
                0.0,
                0.3,
                Color32::from_rgb(0xa1, 0x62, 0x07),
            ));
            let mut leaf = block(
                &v,
                i + 0.05,
                j + 0.05,
                0.3,
                0.3,
                0.3,
                0.45,
                Color32::from_rgb(0x16, 0xa3, 0x4a),
            );
            leaf.depth += 0.01;
            layers.push(leaf);
        }
        for a in &snap.agents {
            let pos = positions[&a.role];
            let dim = matches!(a.state, AgentState::Free);
            layers.push(person(
                &v,
                pos,
                style::role_color(a.role),
                dim,
                a.role == selected,
            ));
        }
        layers.sort_by(|a, b| a.depth.total_cmp(&b.depth));
        for l in layers {
            painter.extend(l.shapes);
        }

        if let Some(model) = &snap.team.model {
            let speed = snap
                .team
                .tokens_per_second
                .map(|s| format!(" · {s:.0} tok/s"))
                .unwrap_or_default();
            painter.text(
                v.at(RACK.i + 0.6, RACK.j + 1.5, 0.0),
                Align2::CENTER_TOP,
                format!("{model}{speed}"),
                label_font.clone(),
                Color32::from_rgb(0x1e, 0x29, 0x3b),
            );
        }

        // Câble vers la salle GPU et bulles.
        for a in &snap.agents {
            let pos = positions[&a.role];
            match &a.state {
                AgentState::Busy(act) => {
                    if act.busy == Busy::Generating {
                        let from = v.tile(pos, 1.3);
                        let to = v.tile(tile(RACK.i + 0.4, RACK.j + 0.3), 2.2);
                        let ctrl = pos2((from.x + to.x) / 2.0, from.y.min(to.y) - v.scale * 2.0);
                        let curve: Vec<Pos2> = (0..=24)
                            .map(|k| {
                                let t = k as f32 / 24.0;
                                let a = from.lerp(ctrl, t);
                                let b = ctrl.lerp(to, t);
                                a.lerp(b, t)
                            })
                            .collect();
                        painter.extend(Shape::dashed_line(
                            &curve,
                            Stroke::new(2.0, Color32::from_rgb(0x25, 0x63, 0xeb)),
                            6.0,
                            5.0,
                        ));
                    }
                    let ticket = act.ticket.map(|t| format!(" · {t}")).unwrap_or_default();
                    let mut lines = vec![format!("{}{ticket}", a.role.title())];
                    lines.push(act.step.clone());
                    if act.busy == Busy::Generating {
                        lines.push(format!("génère… {} tokens", act.tokens));
                    }
                    bubble(&painter, &v, pos, &lines, style::role_color(a.role));
                }
                AgentState::Waiting(_) | AgentState::Free => {}
            }
        }
        if snap.open_questions > 0 {
            let pm = positions[&Role::ProjectManager];
            bubble(
                &painter,
                &v,
                pm,
                &[
                    "Chef de projet".into(),
                    format!("{} question(s) pour vous", snap.open_questions),
                ],
                style::QUESTION,
            );
        }
        let waiting = snap
            .agents
            .iter()
            .filter(|a| matches!(a.state, AgentState::Waiting(_)))
            .count();
        if waiting > 0 {
            let at = tile(2.0, 8.6);
            bubble(
                &painter,
                &v,
                at,
                &[
                    "Machine à café".into(),
                    format!("{waiting} agent(s) attendent leur tour"),
                ],
                Color32::from_rgb(0x7f, 0x1d, 0x1d),
            );
        }

        // Clic : l'agent le plus proche du pointeur.
        let mut clicked = None;
        if response.clicked()
            && let Some(p) = response.interact_pointer_pos()
        {
            clicked = positions
                .iter()
                .map(|(role, t)| (*role, v.tile(*t, 0.6).distance(p)))
                .filter(|(_, dist)| *dist < v.scale * 1.2)
                .min_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(role, _)| role);
        }
        (clicked, moving)
    }

    fn position(&self, role: Role, now: Instant) -> Option<Tile> {
        if let Some(w) = self.walks.get(&role) {
            let t = (now.duration_since(w.start).as_secs_f32() / WALK.as_secs_f32()).min(1.0);
            // Démarrage et arrivée en douceur.
            let t = t * t * (3.0 - 2.0 * t);
            return Some(tile(
                w.from.i + (w.to.i - w.from.i) * t,
                w.from.j + (w.to.j - w.from.j) * t,
            ));
        }
        self.targets.get(&role).copied()
    }
}

/// Mur qui porte une décoration.
#[derive(Clone, Copy)]
enum Wall {
    /// Mur du fond (le long des i).
    Back,
    /// Mur de gauche (le long des j).
    Left,
}

/// Ce qui est accroché au mur.
#[derive(Clone, Copy)]
enum Art {
    Mountain,
    Rocket,
    Check,
    Chart,
    Cup,
    Clock,
}

/// Décoration murale : affiche de motivation ou horloge.
#[derive(Clone, Copy)]
struct Decor {
    wall: Wall,
    from: f32,
    to: f32,
    low: f32,
    high: f32,
    art: Art,
    caption: &'static str,
}

const fn decor(wall: Wall, from: f32, to: f32, low: f32, art: Art, caption: &'static str) -> Decor {
    Decor {
        wall,
        from,
        to,
        low,
        high: low + 1.15,
        art,
        caption,
    }
}

const DECOR: [Decor; 6] = [
    decor(Wall::Back, 3.8, 5.1, 0.75, Art::Mountain, "PERSÉVÉRER"),
    Decor {
        wall: Wall::Back,
        from: 5.75,
        to: 6.35,
        low: 1.35,
        high: 1.95,
        art: Art::Clock,
        caption: "",
    },
    decor(Wall::Back, 7.0, 8.3, 0.75, Art::Rocket, "TESTS D'ABORD"),
    decor(Wall::Left, 2.0, 3.3, 0.75, Art::Check, "ÇA COMPILE !"),
    decor(Wall::Left, 4.4, 5.7, 0.75, Art::Chart, "OBJECTIF"),
    decor(Wall::Left, 6.7, 8.0, 0.75, Art::Cup, "PAUSE CAFÉ"),
];

/// Dessine une décoration. Coordonnées locales : x de 0 (à gauche à
/// l'écran) à 1, y de 0 (en haut) à 1.
fn decoration(painter: &egui::Painter, v: &View, d: &Decor, font: &FontId) {
    let at = |x: f32, y: f32| -> Pos2 {
        let z = d.high - y * (d.high - d.low);
        match d.wall {
            Wall::Back => v.at(d.from + x * (d.to - d.from), 0.0, z),
            Wall::Left => v.at(0.0, d.to - x * (d.to - d.from), z),
        }
    };
    let poly = |points: &[(f32, f32)], fill: Color32| {
        painter.add(Shape::convex_polygon(
            points.iter().map(|&(x, y)| at(x, y)).collect(),
            fill,
            Stroke::NONE,
        ));
    };
    let line = |points: &[(f32, f32)], width: f32, color: Color32| {
        painter.add(Shape::line(
            points.iter().map(|&(x, y)| at(x, y)).collect(),
            Stroke::new(width, color),
        ));
    };
    let disc = |cx: f32, cy: f32, r: f32, fill: Color32, stroke: Stroke| {
        let points = (0..20)
            .map(|k| {
                let a = k as f32 / 20.0 * std::f32::consts::TAU;
                at(cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        painter.add(Shape::convex_polygon(points, fill, stroke));
    };
    let rect = |x0: f32, y0: f32, x1: f32, y1: f32| [(x0, y0), (x1, y0), (x1, y1), (x0, y1)];
    let white = Color32::from_rgb(0xf8, 0xfa, 0xfc);
    let thin = (v.scale / 30.0).max(1.0);

    if let Art::Clock = d.art {
        disc(
            0.5,
            0.5,
            0.48,
            white,
            Stroke::new(thin * 1.5, Color32::from_rgb(0x33, 0x41, 0x55)),
        );
        let dark = Color32::from_rgb(0x1f, 0x29, 0x37);
        line(&[(0.5, 0.5), (0.5, 0.18)], thin * 1.2, dark);
        line(&[(0.5, 0.5), (0.72, 0.6)], thin * 1.6, dark);
        return;
    }

    // Cadre noir et légende, comme les affiches de motivation.
    poly(
        &rect(0.0, 0.0, 1.0, 1.0),
        Color32::from_rgb(0x1f, 0x23, 0x2a),
    );
    let (x0, y0, x1, y1) = (0.08, 0.07, 0.92, 0.74);
    let sx = |x: f32| x0 + x * (x1 - x0);
    let sy = |y: f32| y0 + y * (y1 - y0);
    let background = match d.art {
        Art::Mountain => Color32::from_rgb(0x7d, 0xd3, 0xfc),
        Art::Rocket => Color32::from_rgb(0x1e, 0x3a, 0x8a),
        Art::Check => Color32::from_rgb(0x16, 0xa3, 0x4a),
        Art::Chart => white,
        Art::Cup => Color32::from_rgb(0xfd, 0xe6, 0x8a),
        Art::Clock => white,
    };
    poly(&rect(x0, y0, x1, y1), background);
    match d.art {
        Art::Mountain => {
            disc(
                sx(0.75),
                sy(0.25),
                0.09,
                Color32::from_rgb(0xfd, 0xe0, 0x47),
                Stroke::NONE,
            );
            poly(
                &[(sx(0.0), sy(1.0)), (sx(0.38), sy(0.3)), (sx(0.76), sy(1.0))],
                Color32::from_rgb(0x47, 0x55, 0x69),
            );
            poly(
                &[
                    (sx(0.3), sy(0.45)),
                    (sx(0.38), sy(0.3)),
                    (sx(0.46), sy(0.45)),
                ],
                white,
            );
            poly(
                &[(sx(0.45), sy(1.0)), (sx(0.72), sy(0.5)), (sx(1.0), sy(1.0))],
                Color32::from_rgb(0x33, 0x41, 0x55),
            );
        }
        Art::Rocket => {
            for (x, y) in [
                (0.15, 0.2),
                (0.8, 0.15),
                (0.25, 0.7),
                (0.85, 0.6),
                (0.6, 0.1),
            ] {
                disc(sx(x), sy(y), 0.015, white, Stroke::NONE);
            }
            poly(
                &[
                    (sx(0.5), sy(0.08)),
                    (sx(0.6), sy(0.3)),
                    (sx(0.6), sy(0.68)),
                    (sx(0.4), sy(0.68)),
                    (sx(0.4), sy(0.3)),
                ],
                white,
            );
            disc(
                sx(0.5),
                sy(0.38),
                0.05,
                Color32::from_rgb(0x38, 0xbd, 0xf8),
                Stroke::NONE,
            );
            poly(
                &[
                    (sx(0.42), sy(0.68)),
                    (sx(0.58), sy(0.68)),
                    (sx(0.5), sy(0.95)),
                ],
                Color32::from_rgb(0xf9, 0x73, 0x16),
            );
        }
        Art::Check => {
            line(
                &[
                    (sx(0.22), sy(0.55)),
                    (sx(0.42), sy(0.78)),
                    (sx(0.8), sy(0.22)),
                ],
                thin * 3.0,
                white,
            );
        }
        Art::Chart => {
            let blue = Color32::from_rgb(0x3b, 0x82, 0xf6);
            for (k, h) in [0.3_f32, 0.45, 0.65, 0.9].iter().enumerate() {
                let x = 0.12 + k as f32 * 0.21;
                poly(&rect(sx(x), sy(1.0 - h), sx(x + 0.14), sy(0.98)), blue);
            }
            line(
                &[(sx(0.05), sy(0.98)), (sx(0.95), sy(0.98))],
                thin,
                Color32::from_rgb(0x64, 0x74, 0x8b),
            );
        }
        Art::Cup => {
            let brown = Color32::from_rgb(0x92, 0x40, 0x0e);
            poly(&rect(sx(0.28), sy(0.45), sx(0.66), sy(0.9)), brown);
            line(
                &[
                    (sx(0.66), sy(0.55)),
                    (sx(0.8), sy(0.6)),
                    (sx(0.8), sy(0.72)),
                    (sx(0.66), sy(0.78)),
                ],
                thin * 1.5,
                brown,
            );
            let steam = Color32::from_rgb(0x9c, 0xa3, 0xaf);
            for x in [0.38, 0.47, 0.56] {
                line(
                    &[
                        (sx(x), sy(0.38)),
                        (sx(x + 0.04), sy(0.25)),
                        (sx(x), sy(0.12)),
                    ],
                    thin,
                    steam,
                );
            }
        }
        Art::Clock => {}
    }
    // Légende, dans la pente du mur.
    let slope = 0.5_f32.atan();
    let angle = match d.wall {
        Wall::Back => slope,
        Wall::Left => -slope,
    };
    // Police réduite si la légende dépasse de l'affiche.
    let room = (at(0.92, 0.87) - at(0.08, 0.87)).length();
    let mut galley = painter.layout_no_wrap(d.caption.to_string(), font.clone(), white);
    if galley.size().x > room {
        let size = (font.size * room / galley.size().x).max(4.0);
        galley = painter.layout_no_wrap(d.caption.to_string(), FontId::proportional(size), white);
    }
    let center = at(0.5, 0.87);
    painter.add(
        egui::epaint::TextShape::new(center - galley.size() / 2.0, galley, white)
            .with_angle_and_anchor(angle, Align2::CENTER_CENTER),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_fits_the_floor_in_the_rect() {
        let rect = Rect::from_min_size(pos2(100.0, 50.0), vec2(800.0, 500.0));
        let v = View::fit(rect);
        for (i, j) in [
            (0.0, 0.0),
            (FLOOR.0, 0.0),
            (0.0, FLOOR.1),
            (FLOOR.0, FLOOR.1),
        ] {
            assert!(rect.contains(v.at(i, j, 0.0)), "coin ({i}, {j}) hors cadre");
        }
        assert!(rect.contains(v.at(0.0, 0.0, WALL)));
    }

    #[test]
    fn desks_are_on_the_floor_and_apart() {
        let all: Vec<Tile> = Role::ALL.iter().map(|r| desk(*r).1).collect();
        for (k, a) in all.iter().enumerate() {
            assert!(a.i > 0.0 && a.i < FLOOR.0 && a.j > 0.0 && a.j < FLOOR.1);
            for b in &all[k + 1..] {
                assert!((a.i - b.i).abs() + (a.j - b.j).abs() > 1.0);
            }
        }
    }
}
