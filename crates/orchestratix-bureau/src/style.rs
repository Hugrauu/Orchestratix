//! Couleurs et petits éléments visuels partagés.

use eframe::egui::{self, Color32, RichText};
use orchestratix_core::{Role, Team};

/// Fond des panneaux et cartes.
pub const CARD: Color32 = Color32::from_rgb(0x1f, 0x26, 0x30);
/// Bordures.
pub const BORDER: Color32 = Color32::from_rgb(0x30, 0x36, 0x3d);
/// Texte secondaire.
pub const MUTED: Color32 = Color32::from_rgb(0x9d, 0xa7, 0xb3);
/// Accent des questions du chef de projet.
pub const QUESTION: Color32 = Color32::from_rgb(0x7c, 0x3a, 0xed);

/// Couleur d'une équipe.
pub fn team_color(team: Team) -> Color32 {
    match team {
        Team::Direction => Color32::from_rgb(0xa7, 0x8b, 0xfa),
        Team::GameDesign => Color32::from_rgb(0xf4, 0x72, 0xb6),
        Team::Development => Color32::from_rgb(0x60, 0xa5, 0xfa),
        Team::Test => Color32::from_rgb(0xfb, 0xbf, 0x24),
        Team::Quality => Color32::from_rgb(0x2d, 0xd4, 0xbf),
    }
}

/// Couleur d'un agent (celle de son équipe).
pub fn role_color(role: Role) -> Color32 {
    team_color(role.team())
}

/// Nom court d'une équipe pour la légende.
pub fn team_legend(team: Team) -> &'static str {
    match team {
        Team::Direction => "Direction · chef de projet, architecte",
        Team::GameDesign => "Game design · game designer",
        Team::Development => "Dev · responsable, dev, relecteur, testeur dev",
        Team::Test => "Test · chef testeur, testeur",
        Team::Quality => "Qualité · qualité, release",
    }
}

/// Petite carte « titre / valeur » du bandeau.
pub fn stat(ui: &mut egui::Ui, title: &str, value: &str) {
    egui::Frame::new()
        .fill(CARD)
        .stroke(egui::Stroke::new(1.0, BORDER))
        .corner_radius(8)
        .inner_margin(egui::Margin::symmetric(10, 5))
        .show(ui, |ui| {
            ui.vertical(|ui| {
                ui.label(RichText::new(title).small().color(MUTED));
                ui.label(RichText::new(value).strong());
            });
        });
}

/// Jauge avec son libellé et sa valeur.
pub fn gauge(ui: &mut egui::Ui, label: &str, value: &str, fraction: Option<f32>, hot: bool) {
    ui.horizontal(|ui| {
        ui.label(label);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).strong());
        });
    });
    let color = if hot {
        Color32::from_rgb(0xf5, 0x9e, 0x0b)
    } else {
        Color32::from_rgb(0x60, 0xa5, 0xfa)
    };
    ui.add(
        egui::ProgressBar::new(fraction.unwrap_or(0.0).clamp(0.0, 1.0))
            .desired_height(6.0)
            .fill(color),
    );
    ui.add_space(4.0);
}

/// Polices du système en secours (flèches, symboles absents des polices
/// d'egui) : DejaVu Sans, présente sur Ubuntu.
pub fn add_system_fonts(ctx: &egui::Context) {
    const CANDIDATES: [&str; 2] = [
        "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        "/usr/share/fonts/dejavu/DejaVuSans.ttf",
    ];
    let Some(bytes) = CANDIDATES.iter().find_map(|p| std::fs::read(p).ok()) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "dejavu".into(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(family)
            .or_default()
            .push("dejavu".into());
    }
    ctx.set_fonts(fonts);
}

/// Couleur d'un verdict de CI.
pub fn ci_color(state: orchestratix_store::CiVerdict) -> Color32 {
    use orchestratix_store::CiVerdict;
    match state {
        CiVerdict::Success => Color32::from_rgb(0x4a, 0xde, 0x80),
        CiVerdict::Failure => Color32::from_rgb(0xf8, 0x71, 0x71),
        CiVerdict::Pending => Color32::from_rgb(0xfb, 0xbf, 0x24),
        CiVerdict::None => MUTED,
    }
}

/// Ligne d'un relevé de CI : pastille, nom, puis le détail en petit.
pub fn ci_row(ui: &mut egui::Ui, r: &orchestratix_store::CiRecord) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 5.0, ci_color(r.state));
        let name = orchestratix_view::ci_name(r);
        let text = egui::RichText::new(format!("{name} : {}", r.state.label()));
        if r.url.is_empty() {
            ui.add(egui::Label::new(text).truncate());
        } else {
            ui.add(egui::Hyperlink::from_label_and_url(text, &r.url))
                .on_hover_text("Ouvrir le journal de la CI dans le navigateur");
        }
    });
    if !r.detail.is_empty() {
        ui.add(egui::Label::new(egui::RichText::new(&r.detail).small().color(MUTED)).wrap());
    }
}
