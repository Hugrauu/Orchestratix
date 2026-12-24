//! La fenêtre : bandeaux, open space, fiche de l'agent, console.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Child;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, RichText};
use orchestratix_core::{Role, SkillSet, Team};
use orchestratix_store::{Question, Store, TicketEvent};
use orchestratix_view::machine::{energy_label, gigabytes, megabytes};
use orchestratix_view::{AgentState, MachineSampler, MachineStats, Snapshot};

use crate::style::{self, BORDER, CARD, MUTED};
use orchestratix_view::command::{COMMANDS, Launcher, Run, interrupt};

/// Intervalle entre deux lectures de la base et de la machine.
const REFRESH: Duration = Duration::from_secs(1);

/// Réglages de `config.toml` ; illisibles, les valeurs par défaut (la
/// commande `orchestratix config` dit ce qui ne va pas).
fn load_config() -> orchestratix_config::Config {
    orchestratix_config::Config::load().unwrap_or_default()
}

/// L'application.
pub struct App {
    store: Store,
    base: PathBuf,
    launcher: Launcher,
    /// Réglages de `config.toml`, relus après chaque commande.
    settings: orchestratix_config::Config,
    cpu_rendering: bool,
    sampler: MachineSampler,
    snap: Snapshot,
    machine: MachineStats,
    last_refresh: Option<Instant>,
    error: Option<String>,
    selected: Role,
    journal: Vec<(String, String)>,
    command: String,
    run: Option<Run>,
    show_output: bool,
    /// Questions sans réponse ouvertes dans la fenêtre, avec l'adresse de
    /// leur ticket Forgejo une fois publiées.
    questions: Option<Vec<(Question, Option<String>)>>,
    team: Option<Child>,
    confirm_stop: bool,
    office: crate::office::Office,
    /// Dépôts Forgejo accessibles, pour le choix du dépôt courant.
    repos: Vec<String>,
    /// Liste des dépôts en cours de lecture (`orchestratix depot liste`).
    repo_list: Option<Run>,
    /// Modèles installés dans Ollama, pour le choix du modèle des agents.
    models: Vec<String>,
    /// Liste des modèles en cours de lecture (`orchestratix modele liste`).
    model_list: Option<Run>,
    /// Fenêtre « Nouveau dépôt » : nom et instructions de départ.
    new_repo: Option<(String, String)>,
    /// Relire les réglages quand la commande en cours sera finie.
    reload_after_run: bool,
    /// Compétences des agents (de base et personnelles).
    skills: SkillSet,
    ctx: egui::Context,
}

impl App {
    /// Prépare la fenêtre.
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        store: Store,
        base: PathBuf,
        launcher: Launcher,
        cpu_rendering: bool,
    ) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        style::add_system_fonts(&cc.egui_ctx);
        let disk = base.parent().unwrap_or(&base).to_path_buf();
        Self {
            store,
            base,
            launcher,
            cpu_rendering,
            sampler: MachineSampler::new(disk),
            snap: Snapshot::default(),
            machine: MachineStats::default(),
            last_refresh: None,
            error: None,
            selected: Role::Developer,
            journal: Vec::new(),
            command: String::new(),
            run: None,
            show_output: false,
            questions: None,
            team: None,
            confirm_stop: false,
            office: crate::office::Office::default(),
            repos: Vec::new(),
            repo_list: None,
            models: Vec::new(),
            settings: load_config(),
            model_list: None,
            new_repo: None,
            reload_after_run: false,
            skills: load_skills(),
            ctx: cc.egui_ctx.clone(),
        }
        .with_repository_list(&cc.egui_ctx)
    }

    /// Lit la liste des dépôts en fond, sans l'afficher dans la console.
    fn with_repository_list(mut self, ctx: &egui::Context) -> Self {
        self.list_repositories(ctx);
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        self.model_list = self.launcher.run("modele liste", wake).ok();
        self
    }

    fn list_repositories(&mut self, ctx: &egui::Context) {
        let ctx = ctx.clone();
        self.repo_list = self
            .launcher
            .run("depot liste", move || ctx.request_repaint())
            .ok();
    }

    /// Lance une commande qui change les réglages (dépôt ou modèle courant).
    fn launch_settings_command(&mut self, ctx: &egui::Context, line: String) {
        self.launch(ctx, line);
        self.reload_after_run = self.run.is_some();
    }

    fn refresh(&mut self) {
        self.machine = self.sampler.sample();
        match Snapshot::load(&self.store, self.launcher.current_repository().as_deref()) {
            Ok(s) => {
                self.snap = s;
                self.error = None;
            }
            Err(e) => self.error = Some(e.to_string()),
        }
        self.journal = match self.selected_ticket() {
            Some(id) => self
                .store
                .events(id)
                .unwrap_or_default()
                .into_iter()
                .rev()
                .take(8)
                .map(|e: TicketEvent| {
                    let time = self.store.local_time(&e.at).unwrap_or_default();
                    (time, e.note.lines().next().unwrap_or("").to_string())
                })
                .collect(),
            None => Vec::new(),
        };
        if let Some(list) = &self.repo_list
            && let Some(ok) = list.outcome()
        {
            if ok {
                let lines = list
                    .output
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                self.repos = lines
                    .into_iter()
                    .map(|l| l.trim().to_string())
                    .filter(|l| orchestratix_forgejo_name(l))
                    .collect();
            }
            self.repo_list = None;
        }
        if let Some(list) = &self.model_list
            && let Some(ok) = list.outcome()
        {
            if ok {
                self.models = list
                    .output
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .iter()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty() && !l.contains(' '))
                    .collect();
            }
            self.model_list = None;
        }
        if self.reload_after_run && self.run.as_ref().is_some_and(|r| r.outcome().is_some()) {
            self.reload_after_run = false;
            self.launcher.reload_settings();
            self.settings = load_config();
            self.skills = load_skills();
            // Un dépôt vient peut-être d'être créé.
            let ctx = self.ctx.clone();
            self.list_repositories(&ctx);
        }
        // Équipe lancée d'ici puis terminée : on relève sa fin.
        if let Some(child) = &mut self.team
            && child.try_wait().ok().flatten().is_some()
        {
            self.team = None;
        }
        self.last_refresh = Some(Instant::now());
    }

    fn selected_ticket(&self) -> Option<orchestratix_core::TicketId> {
        match &self
            .snap
            .agents
            .iter()
            .find(|a| a.role == self.selected)?
            .state
        {
            AgentState::Busy(a) => a.ticket,
            AgentState::Waiting(steps) => steps.first().and_then(|(s, _)| s.ticket()),
            AgentState::Free => None,
        }
    }

    fn launch(&mut self, ctx: &egui::Context, line: String) {
        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        match self.launcher.run(&line, wake) {
            Ok(run) => {
                self.run = Some(run);
                self.show_output = true;
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Orchestratix").strong());
            let t = self.snap.team.clone();
            let team = match (&t.running, &t.since) {
                (true, Some(since)) => format!("équipe au travail depuis {since}"),
                (true, None) => "équipe au travail".into(),
                (false, _) => "équipe arrêtée".into(),
            };
            ui.label(RichText::new(team).color(MUTED));
            ui.separator();
            self.repository_picker(ui);
            ui.separator();
            self.model_picker(ui);
            ui.separator();
            let mut free = self.settings.free_wheel();
            if ui
                .checkbox(&mut free, "Roue libre")
                .on_hover_text(
                    "Le chef de projet prend toutes les décisions sans vous attendre : questions, \
dossiers, cahier des charges, recette et livraison. Une équipe déjà lancée en tient compte à son \
action suivante.",
                )
                .changed()
            {
                let ctx = ui.ctx().clone();
                let state = if free { "oui" } else { "non" };
                self.launch_settings_command(&ctx, format!("roue-libre {state}"));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.snap.team.running {
                    if ui.button("Arrêter l'équipe").clicked() {
                        self.confirm_stop = true;
                    }
                } else if ui.button("Lancer l'équipe").clicked() {
                    let log = self.base.with_file_name("equipe.log");
                    match self.launcher.start_team(&log) {
                        Ok(child) => self.team = Some(child),
                        Err(e) => self.error = Some(e),
                    }
                }
                let n = self.snap.open_questions;
                if n > 0 {
                    let text = RichText::new(format!("{n} question(s) pour vous"))
                        .strong()
                        .color(Color32::from_rgb(0xe9, 0xd5, 0xff));
                    if ui
                        .add(egui::Button::new(text).fill(Color32::from_rgb(0x2e, 0x1f, 0x4d)))
                        .clicked()
                    {
                        self.open_questions();
                    }
                }
                let rendering = if self.cpu_rendering {
                    "Rendu CPU"
                } else {
                    "Rendu GPU (OpenGL)"
                };
                ui.label(RichText::new(format!("{rendering} · 1 image/s")).color(MUTED))
                    .on_hover_text(
                        "12 images/s quand un agent marche ; en pause quand la fenêtre est cachée",
                    );
            });
        });
    }

    /// Choix du dépôt courant et création d'un dépôt.
    fn repository_picker(&mut self, ui: &mut egui::Ui) {
        let current = self.launcher.current_repository();
        ui.label(RichText::new("Projet en cours").color(MUTED));
        let mut choices = self.repos.clone();
        if let Some(c) = &current
            && !choices.contains(c)
        {
            choices.insert(0, c.clone());
        }
        let mut picked = None;
        egui::ComboBox::from_id_salt("depot")
            .selected_text(current.as_deref().unwrap_or("aucun"))
            .width(180.0)
            .show_ui(ui, |ui| {
                if choices.is_empty() {
                    ui.label(
                        RichText::new(if self.repo_list.is_some() {
                            "lecture de Forgejo…"
                        } else {
                            "aucun dépôt trouvé dans Forgejo"
                        })
                        .color(MUTED),
                    );
                }
                for name in &choices {
                    if ui
                        .selectable_label(current.as_ref() == Some(name), name)
                        .clicked()
                        && current.as_ref() != Some(name)
                    {
                        picked = Some(name.clone());
                    }
                }
            })
            .response
            .on_hover_text(
                "Projet en cours : le seul dépôt sur lequel travaillent les agents. \
Une équipe déjà lancée en change à son action suivante.",
            );
        if let Some(name) = picked {
            let ctx = ui.ctx().clone();
            self.launch_settings_command(&ctx, format!("depot choisir {}", quote(&name)));
        }
        if ui
            .button("Nouveau projet…")
            .on_hover_text("Crée un dépôt prêt pour les agents, avec des instructions de départ")
            .clicked()
        {
            self.new_repo = Some((String::new(), String::new()));
        }
    }

    /// Choix du modèle de tous les agents (le détail par rôle est sur la
    /// page web et dans `orchestratix modeles`).
    fn model_picker(&mut self, ui: &mut egui::Ui) {
        let current = self.settings.model("developpeur");
        ui.label(RichText::new("Modèle").color(MUTED));
        let mut choices = self.models.clone();
        if !choices.contains(&current) {
            choices.insert(0, current.clone());
        }
        let mut picked = None;
        egui::ComboBox::from_id_salt("modele")
            .selected_text(current.as_str())
            .width(150.0)
            .show_ui(ui, |ui| {
                if self.models.is_empty() {
                    ui.label(
                        RichText::new(if self.model_list.is_some() {
                            "lecture d'Ollama…"
                        } else {
                            "Ollama ne répond pas"
                        })
                        .color(MUTED),
                    );
                }
                for name in &choices {
                    if ui.selectable_label(*name == current, name).clicked() && *name != current {
                        picked = Some(name.clone());
                    }
                }
            })
            .response
            .on_hover_text(
                "Modèle de tous les agents (efface les choix par rôle). \
Une équipe déjà lancée le prend en compte à son redémarrage.",
            );
        if let Some(name) = picked {
            let ctx = ui.ctx().clone();
            self.launch_settings_command(&ctx, format!("modele choisir {}", quote(&name)));
        }
    }

    fn stats_bar(&mut self, ui: &mut egui::Ui) {
        let t = self.snap.team.clone();
        ui.horizontal_wrapped(|ui| {
            style::stat(
                ui,
                "Modèle",
                t.model.as_deref().unwrap_or("aucun pour l'instant"),
            );
            style::stat(
                ui,
                "Débit",
                &t.tokens_per_second
                    .map(|s| format!("{s:.0} tokens/s"))
                    .unwrap_or_else(|| "—".into()),
            );
            let gpu = if t.gpu_busy { "génère" } else { "libre" };
            style::stat(
                ui,
                "File GPU",
                &format!("{gpu} · {} en attente", t.gpu_waiting),
            );
            let c = &self.snap.tickets;
            let blocked = if c.blocked > 0 {
                format!(" · {} bloqués", c.blocked)
            } else {
                String::new()
            };
            style::stat(
                ui,
                "Tickets",
                &format!(
                    "{} à faire · {} en cours{blocked} · {} terminés",
                    c.todo, c.in_progress, c.done
                ),
            );
            let r = &self.snap.requirements;
            style::stat(
                ui,
                "Exigences conformes",
                &format!("{} / {}", r.compliant, r.total),
            );
            let power = self
                .machine
                .power
                .map(|p| format!("≈ {:.0} W", p.total_watts))
                .unwrap_or_else(|| "—".into());
            let session = t
                .energy_wh
                .map(|wh| format!(" · séance {}", energy_label(wh)))
                .unwrap_or_default();
            style::stat(ui, "Électricité", &format!("{power}{session}"));
            style::stat(ui, "CI", &ci_overview(&self.snap.ci));
        });
    }

    fn open_questions(&mut self) {
        match self.store.questions(None) {
            Ok(qs) => {
                let forgejo = self.settings.forgejo_url();
                let forgejo = forgejo.trim_end_matches('/').to_string();
                self.questions = Some(
                    qs.into_iter()
                        .filter(|q| q.waits_for_conductor())
                        .map(|q| {
                            let repo = self.store.ticket(q.ticket).ok().and_then(|t| t.repository);
                            let url = repo
                                .zip(q.issue)
                                .map(|(r, n)| format!("{forgejo}/{r}/issues/{n}"));
                            (q, url)
                        })
                        .collect(),
                );
            }
            Err(e) => self.error = Some(e.to_string()),
        }
    }

    fn left_panel(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("gauche")
            .show(ui, |ui| self.left_content(ui));
    }

    fn left_content(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("Équipes").strong());
        for team in Team::ALL {
            ui.horizontal(|ui| {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(10.0, 10.0), egui::Sense::hover());
                ui.painter()
                    .circle_filled(rect.center(), 5.0, style::team_color(team));
                ui.label(style::team_legend(team));
            });
        }
        ui.add_space(10.0);
        ui.label(RichText::new("Machine").strong());
        let m = &self.machine;
        let frac = |u: Option<u64>, t: Option<u64>| match (u, t) {
            (Some(u), Some(t)) if t > 0 => Some(u as f32 / t as f32),
            _ => None,
        };
        let pair = |u: Option<u64>, t: Option<u64>| match (u, t) {
            (Some(u), Some(t)) => format!(
                "{} / {}",
                gigabytes(u).trim_end_matches(" Go"),
                gigabytes(t)
            ),
            _ => "?".into(),
        };
        let pct = |p: Option<f32>| p.map(|p| format!("{p:.0} %")).unwrap_or_else(|| "?".into());
        style::gauge(
            ui,
            "CPU",
            &pct(m.cpu_percent),
            m.cpu_percent.map(|p| p / 100.0),
            false,
        );
        style::gauge(
            ui,
            "RAM",
            &pair(m.ram_used, m.ram_total),
            frac(m.ram_used, m.ram_total),
            false,
        );
        match &m.gpu {
            Some(g) => {
                style::gauge(
                    ui,
                    "GPU",
                    &pct(g.busy_percent),
                    g.busy_percent.map(|p| p / 100.0),
                    true,
                );
                style::gauge(
                    ui,
                    "VRAM",
                    &pair(g.vram_used, g.vram_total),
                    frac(g.vram_used, g.vram_total),
                    true,
                );
                if let Some(c) = g.temperature {
                    style::gauge(
                        ui,
                        "Température GPU",
                        &format!("{c:.0} °C"),
                        Some(c / 100.0),
                        true,
                    );
                }
            }
            None => {
                ui.label(RichText::new("Carte graphique AMD non trouvée").color(MUTED));
            }
        }
        style::gauge(
            ui,
            "Disque",
            &pair(m.disk_used, m.disk_total),
            frac(m.disk_used, m.disk_total),
            false,
        );
        ui.add_space(6.0);
        ui.label(RichText::new("Électricité").strong());
        match &m.power {
            Some(p) => {
                ui.label(p.summary());
            }
            None => {
                ui.label(RichText::new("mesure au prochain relevé").color(MUTED));
            }
        }
        let t = &self.snap.team;
        if let Some(wh) = t.energy_wh {
            ui.label(format!("Séance : {}", energy_label(wh)));
        }
        if let Some(wh) = t.total_energy_wh {
            ui.label(format!("Total : {}", energy_label(wh)));
        }
        ui.add_space(10.0);
        ui.label(RichText::new("CI").strong());
        if self.snap.ci.is_empty() {
            ui.label(
                RichText::new("relevée toutes les 30 s pendant que l'équipe travaille")
                    .small()
                    .color(MUTED),
            );
        }
        for r in &self.snap.ci {
            style::ci_row(ui, r);
        }
        if let Some(rss) = m.self_rss {
            ui.add_space(6.0);
            ui.label(
                RichText::new(format!("Cette fenêtre : {} de RAM", megabytes(rss)))
                    .small()
                    .color(MUTED),
            );
        }
    }

    fn right_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(6.0);
        ui.label(RichText::new("FICHE DE L'AGENT").small().color(MUTED));
        let role = self.selected;
        ui.label(RichText::new(role.title()).heading().strong());
        ui.label(RichText::new(role.summary()).color(MUTED));
        ui.add_space(6.0);
        if let Some(agent) = self.snap.agents.iter().find(|a| a.role == role) {
            egui::Frame::new()
                .fill(CARD)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .corner_radius(8)
                .inner_margin(8)
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(agent.state.summary());
                });
        }
        self.skills_section(ui, role);
        if let Some(ticket) = self.selected_ticket() {
            for r in self.snap.ci.iter().filter(|r| r.ticket == Some(ticket)) {
                ui.add_space(6.0);
                style::ci_row(ui, r);
            }
        }
        if !self.journal.is_empty() {
            ui.add_space(8.0);
            ui.label(RichText::new("Journal du ticket").strong());
            for (time, note) in &self.journal {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(time).color(MUTED));
                    ui.label(note);
                });
            }
        }
        ui.add_space(8.0);
        ui.label(RichText::new("Fil d'actualité").strong());
        egui::ScrollArea::vertical().id_salt("fil").show(ui, |ui| {
            for f in &self.snap.feed {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&f.time).color(MUTED));
                    ui.label(format!(
                        "{} {}",
                        f.reference(),
                        f.note.lines().next().unwrap_or("")
                    ));
                });
            }
        });
    }

    /// Compétences du poste, à cocher ou décocher.
    fn skills_section(&mut self, ui: &mut egui::Ui, role: Role) {
        let skills: Vec<_> = self.skills.for_role(role).cloned().collect();
        if skills.is_empty() {
            return;
        }
        let active = skills
            .iter()
            .filter(|s| self.skills.is_active(role, s))
            .count();
        let mut toggle = None;
        ui.add_space(6.0);
        egui::CollapsingHeader::new(format!("Compétences ({active}/{})", skills.len()))
            .id_salt(("competences", role.key()))
            .default_open(true)
            .show(ui, |ui| {
                for skill in &skills {
                    let mut on = self.skills.is_active(role, skill);
                    let response = ui
                        .add_enabled(
                            skill.enabled,
                            egui::Checkbox::new(&mut on, skill.name.as_str()),
                        )
                        .on_hover_text(skill_tooltip(skill));
                    if response.changed() {
                        toggle = Some((skill.name.clone(), !on));
                    }
                }
                ui.label(
                    RichText::new("Les vôtres : ~/.config/orchestratix/skills/")
                        .small()
                        .color(MUTED),
                );
            });
        if let Some((name, disable)) = toggle {
            let verb = if disable { "desactiver" } else { "activer" };
            let line = format!("competences --poste {} --{verb} {name}", role.key());
            let ctx = self.ctx.clone();
            self.launch_settings_command(&ctx, line);
        }
    }

    fn bottom_bar(&mut self, ui: &mut egui::Ui) {
        if self.show_output
            && let Some(run) = &self.run
        {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let state = match run.outcome() {
                    None => "en cours…",
                    Some(true) => "terminée",
                    Some(false) => "en erreur",
                };
                ui.label(RichText::new(format!("orchestratix {} : {state}", run.line)).strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Masquer").clicked() {
                        self.show_output = false;
                    }
                });
            });
            egui::ScrollArea::vertical()
                .id_salt("sortie")
                .max_height(160.0)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                    let lines = run
                        .output
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for l in lines.iter() {
                        ui.label(RichText::new(l).monospace());
                    }
                });
            ui.separator();
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("Commande");
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.command)
                    .font(egui::TextStyle::Monospace)
                    .hint_text("menage --essai")
                    .desired_width(260.0),
            );
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if (enter || ui.button("Lancer").clicked()) && !self.command.trim().is_empty() {
                let line = std::mem::take(&mut self.command);
                self.launch(ui.ctx(), line);
            }
            for (cmd, help) in COMMANDS {
                let name = cmd.split_whitespace().next().unwrap_or(cmd);
                let shown = if cmd.starts_with("ticket ") || cmd.starts_with("ordre ") {
                    cmd.trim()
                } else {
                    name
                };
                if ui
                    .add(egui::Button::new(RichText::new(shown).monospace().small()))
                    .on_hover_text(help)
                    .clicked()
                {
                    self.command = cmd.to_string();
                    edit.request_focus();
                }
            }
            let orders = self.snap.orders.len();
            if orders > 0 {
                ui.label(RichText::new(format!("Ordres en attente : {orders}")).color(MUTED));
            }
        });
    }

    /// Dessine l'open space ; vrai si un agent est en train de marcher.
    fn office(&mut self, ui: &mut egui::Ui) -> bool {
        let (clicked, moving) = self.office.show(ui, &self.snap, self.selected);
        if let Some(role) = clicked {
            self.selected = role;
            self.last_refresh = None;
        }
        moving
    }

    fn questions_modal(&mut self, ctx: &egui::Context) {
        let Some(questions) = &self.questions else {
            return;
        };
        let mut close = false;
        egui::Modal::new(egui::Id::unique("questions")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new("Questions des agents").heading().strong());
            ui.label(
                RichText::new(
                    "Chaque question est un ticket Forgejo qui vous est assigné (étiquette « question ») : \
répondez-y en commentaire, la réponse est transmise à l'agent. L'équipe continue le reste en attendant.",
                )
                .small()
                .color(MUTED),
            );
            ui.add_space(6.0);
            let mut by_ticket: BTreeMap<u64, Vec<&(Question, Option<String>)>> = BTreeMap::new();
            for q in questions {
                by_ticket.entry(q.0.ticket.0).or_default().push(q);
            }
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                for (ticket, qs) in by_ticket {
                    ui.label(RichText::new(format!("Ticket #{ticket}")).color(MUTED));
                    for (q, url) in qs {
                        ui.label(
                            RichText::new(format!(
                                "{} · {}",
                                q.asked_by.title().to_lowercase(),
                                q.text
                            ))
                            .color(Color32::WHITE),
                        );
                        match (url, q.issue) {
                            (Some(url), Some(n)) => {
                                ui.hyperlink_to(format!("Répondre dans Forgejo (#{n})"), url);
                            }
                            _ => {
                                ui.label(
                                    RichText::new("Publiée dans Forgejo à la prochaine synchronisation")
                                        .small()
                                        .color(MUTED),
                                );
                            }
                        }
                        ui.add_space(4.0);
                    }
                }
            });
            ui.add_space(6.0);
            if ui.button("Fermer").clicked() {
                close = true;
            }
        });
        if close {
            self.questions = None;
            self.last_refresh = None;
        }
    }

    fn new_repository_modal(&mut self, ctx: &egui::Context) {
        let Some((name, instructions)) = &mut self.new_repo else {
            return;
        };
        let mut close = false;
        let mut create = None;
        egui::Modal::new(egui::Id::unique("nouveau-depot")).show(ctx, |ui| {
            ui.set_width(560.0);
            ui.label(RichText::new("Nouveau projet").heading().strong());
            ui.label(
                RichText::new(
                    "Dépôt privé dans Forgejo, avec un projet Godot 4 vide, les tests GUT en CI \
et les comptes des agents. Il devient le projet en cours.",
                )
                .small()
                .color(MUTED),
            );
            ui.add_space(6.0);
            ui.label("Nom");
            ui.add(
                egui::TextEdit::singleline(name)
                    .desired_width(f32::INFINITY)
                    .hint_text("casse-briques"),
            );
            ui.add_space(4.0);
            ui.label("Indications pour le chef de projet");
            ui.add(
                egui::TextEdit::multiline(instructions)
                    .desired_rows(6)
                    .desired_width(f32::INFINITY)
                    .hint_text(
                        "Ce que l'équipe doit construire. Le chef de projet en fait un objectif, \
vous pose ses questions puis écrit le cahier des charges.",
                    ),
            );
            let valid = !name.trim().is_empty()
                && name
                    .trim()
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
            if !name.trim().is_empty() && !valid {
                ui.colored_label(
                    Color32::from_rgb(0xf8, 0x71, 0x71),
                    "Lettres sans accent, chiffres, - _ . seulement",
                );
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(valid, egui::Button::new(RichText::new("Créer").strong()))
                    .clicked()
                {
                    let mut line = format!("depot creer {}", quote(name.trim()));
                    if !instructions.trim().is_empty() {
                        line.push_str(&format!(" --objectif {}", quote(instructions.trim())));
                    }
                    create = Some(line);
                }
                if ui.button("Annuler").clicked() {
                    close = true;
                }
            });
        });
        if let Some(line) = create {
            self.launch_settings_command(ctx, line);
            close = true;
        }
        if close {
            self.new_repo = None;
        }
    }

    fn stop_modal(&mut self, ctx: &egui::Context) {
        if !self.confirm_stop {
            return;
        }
        egui::Modal::new(egui::Id::unique("arret")).show(ctx, |ui| {
            ui.label(RichText::new("Arrêter l'équipe ?").heading().strong());
            ui.label(
                "L'étape en cours est interrompue, comme un Ctrl+C dans le terminal. Elle sera reprise à la prochaine séance.",
            );
            ui.horizontal(|ui| {
                if ui.button("Arrêter").clicked() {
                    if let Some(pid) = self.store.team_status().ok().and_then(|s| s.pid)
                        && let Err(e) = interrupt(pid)
                    {
                        self.error = Some(format!("arrêt impossible : {e}"));
                    }
                    self.confirm_stop = false;
                    self.last_refresh = None;
                }
                if ui.button("Annuler").clicked() {
                    self.confirm_stop = false;
                }
            });
        });
    }
}

/// Met un texte entre guillemets pour `split_words`.
/// Résumé de la CI pour le bandeau : « main verte · PR 2 vertes, 1 rouge ».
/// Compétences de base et personnelles, relues après chaque réglage.
fn load_skills() -> SkillSet {
    let mut set = SkillSet::builtin();
    if let Some(dir) = orchestratix_view::command::skills_dir() {
        // Les fichiers invalides sont signalés par « orchestratix competences ».
        let _ = set.load_dir(&dir);
    }
    set
}

/// Bulle d'aide d'une compétence : description, conditions et consignes.
fn skill_tooltip(skill: &orchestratix_core::Skill) -> String {
    let mut text = format!("{} ({})", skill.description, skill.origin);
    if let Some(p) = &skill.project {
        text.push_str(&format!("\nProjet : {p}"));
    }
    if !skill.steps.is_empty() {
        text.push_str(&format!("\nÉtapes : {}", skill.steps.join(", ")));
    }
    if !skill.keywords.is_empty() {
        text.push_str(&format!("\nMots : {}", skill.keywords.join(", ")));
    }
    if !skill.enabled {
        text.push_str("\nCoupée dans son fichier (actif: non).");
    }
    text.push_str(&format!("\n\n{}", skill.body));
    text
}

fn ci_overview(records: &[orchestratix_store::CiRecord]) -> String {
    use orchestratix_store::CiVerdict;
    if records.is_empty() {
        return "—".into();
    }
    let mut parts = Vec::new();
    for r in records.iter().filter(|r| r.is_main()) {
        parts.push(format!("{} {}", r.title, r.state.label()));
    }
    let prs: Vec<_> = records.iter().filter(|r| !r.is_main()).collect();
    if !prs.is_empty() {
        let count = |v: CiVerdict| prs.iter().filter(|r| r.state == v).count();
        let mut p = Vec::new();
        for (v, one, many) in [
            (CiVerdict::Success, "verte", "vertes"),
            (CiVerdict::Failure, "rouge", "rouges"),
            (CiVerdict::Pending, "en cours", "en cours"),
            (CiVerdict::None, "sans CI", "sans CI"),
        ] {
            let n = count(v);
            if n > 0 {
                p.push(format!("{n} {}", if n > 1 { many } else { one }));
            }
        }
        parts.push(format!("PR : {}", p.join(", ")));
    }
    parts.join(" · ")
}

/// Vrai pour un nom de dépôt `proprietaire/nom`.
fn orchestratix_forgejo_name(line: &str) -> bool {
    matches!(line.split_once('/'), Some((o, n)) if !o.is_empty() && !n.is_empty() && !n.contains('/'))
        && !line.contains(char::is_whitespace)
}

fn quote(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // Rafraîchi une fois par seconde, seulement quand la fenêtre est
        // dessinée : cachée, elle ne demande plus rien et ne coûte rien.
        if self.last_refresh.is_none_or(|t| t.elapsed() >= REFRESH) {
            self.refresh();
        }
        let ctx = ui.ctx().clone();

        egui::Panel::top("titre").show(ui, |ui| self.top_bar(ui));
        egui::Panel::top("chiffres").show(ui, |ui| {
            ui.add_space(4.0);
            self.stats_bar(ui);
            ui.add_space(4.0);
        });
        egui::Panel::bottom("commande").show(ui, |ui| {
            ui.add_space(4.0);
            self.bottom_bar(ui);
            if let Some(e) = &self.error {
                ui.colored_label(Color32::from_rgb(0xf8, 0x71, 0x71), e);
            }
            ui.add_space(4.0);
        });
        egui::Panel::left("machine")
            .default_size(230.0)
            .show(ui, |ui| self.left_panel(ui));
        egui::Panel::right("fiche")
            .default_size(300.0)
            .show(ui, |ui| self.right_panel(ui));
        let moving = egui::CentralPanel::no_frame()
            .show(ui, |ui| {
                ui.painter()
                    .rect_filled(ui.max_rect(), 0.0, Color32::from_rgb(0x1e, 0x25, 0x30));
                self.office(ui)
            })
            .inner;
        // Une image par seconde ; environ 12 pendant qu'un agent marche.
        ctx.request_repaint_after(if moving {
            Duration::from_millis(80)
        } else {
            REFRESH
        });

        self.questions_modal(&ctx);
        self.new_repository_modal(&ctx);
        self.stop_modal(&ctx);
    }
}
