//! Page web du démon : piloter Orchestratix depuis le téléphone.
//!
//! La page est faite pour être ouverte à travers le VPN WireGuard (voir
//! `deploy/acces-distant/`) : elle n'écoute que sur l'adresse donnée par
//! `page_web.adresse` de `config.toml` (par défaut `127.0.0.1:7878`).
//!
//! Elle ne refait aucune règle : l'état vient de la base (le même
//! [`Snapshot`] que la fenêtre), et chaque bouton lance le programme
//! `orchestratix`, comme la fenêtre (voir [`orchestratix_view::command`]).
//!
//! Sécurité : un jeton (`ORCHESTRATIX_WEB_JETON`) ouvre la page une fois par
//! appareil (`/entrer?jeton=…`, ou tapé dans le formulaire de la page
//! d'accès), puis un cookie le garde un an. Le cookie est `SameSite=Lax` :
//! `Strict` n'était pas envoyé quand la page avait été ouverte depuis une
//! autre application (lecteur de QR code), même au rechargement. Un autre
//! site ne peut toujours pas envoyer d'ordre à la place du chef d'orchestre : `Lax` ne
//! part pas avec un POST venu d'ailleurs, et l'en-tête `Origin` est vérifié.
//! Pas de JavaScript, pas de ressource externe.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::{Form, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use orchestratix_agents::metrics::{self, Metrics};
use orchestratix_config::{Config as Settings, MODEL_ROLES, RoleModel};
use orchestratix_core::{Ticket, TicketStatus};
use orchestratix_ollama::{InstalledModel, LoadedModel, OllamaClient};
use orchestratix_store::{CiVerdict, Dossier, DossierKind, Question, Store};
use orchestratix_view::command::{COMMANDS, Launcher, Run, interrupt, split_words};
use orchestratix_view::{AgentState, MachineSampler, MachineStats, Snapshot, ci_name};
use serde::Deserialize;

use crate::update::{Progress, Updater};
use tracing::{info, warn};

/// Nom du cookie qui garde le jeton.
const COOKIE: &str = "orchestratix";
/// Commandes gardées en mémoire (avec leur sortie).
const KEPT_RUNS: usize = 20;
/// Lignes de sortie affichées par commande.
const SHOWN_LINES: usize = 300;

/// Réglages de la page web.
pub struct Config {
    /// Adresse d'écoute (celle du PC dans le VPN, par exemple 10.66.0.1:7878).
    pub address: SocketAddr,
    /// Jeton d'entrée.
    pub token: String,
    /// Base d'Orchestratix.
    pub base: PathBuf,
    /// Lance le programme `orchestratix`.
    pub launcher: Launcher,
    /// Mise à jour à distance, si l'on sait où sont les sources.
    pub updater: Option<Updater>,
}

struct Shared {
    token: String,
    /// Client HTTP vers Forgejo (sans suivre les redirections : le
    /// navigateur les suit lui-même).
    forgejo_http: reqwest::Client,
    /// Adresse de Forgejo imposée (tests) ; sinon celle des réglages.
    forgejo_url: Option<String>,
    base: PathBuf,
    launcher: Launcher,
    updater: Option<Updater>,
    sampler: Mutex<MachineSampler>,
    runs: Mutex<VecDeque<(u64, Run)>>,
    next_run: Mutex<u64>,
}

type AppState = Arc<Shared>;

/// Écoute et sert la page. Si l'adresse n'existe pas encore (le VPN n'est
/// pas monté au démarrage de la machine), réessaie toutes les 10 secondes.
pub async fn serve(config: Config) {
    let address = config.address;
    // Le disque surveillé est celui de la base.
    let disk = config.base.parent().unwrap_or(&config.base).to_path_buf();
    let app = router(Arc::new(Shared {
        forgejo_http: forgejo_client(),
        forgejo_url: None,
        token: config.token,
        base: config.base,
        launcher: config.launcher,
        updater: config.updater,
        sampler: Mutex::new(MachineSampler::new(disk)),
        runs: Mutex::new(VecDeque::new()),
        next_run: Mutex::new(1),
    }));
    let listener = loop {
        match tokio::net::TcpListener::bind(address).await {
            Ok(l) => break l,
            Err(e) => {
                warn!(%address, "page web : écoute impossible ({e}), nouvel essai dans 10 s");
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        }
    };
    info!(%address, "page web prête");
    if let Err(e) = axum::serve(listener, app).await {
        warn!("page web arrêtée : {e}");
    }
}

fn forgejo_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        // Forgejo est sur la machine : jamais par un proxy.
        .no_proxy()
        .timeout(Duration::from_secs(120))
        .build()
        .expect("client HTTP")
}

fn router(state: AppState) -> Router {
    let private = Router::new()
        .route("/", get(portal))
        .route(
            "/accueil",
            get(|State(s): State<AppState>| show(s, Tab::Home)),
        )
        .route(
            "/projets",
            get(|State(s): State<AppState>| show(s, Tab::Projects)).post(project_action),
        )
        .route("/projets/nouveau", post(new_project))
        .route("/projets/retirer", get(confirm_removal))
        .route(
            "/equipe",
            get(|State(s): State<AppState>| show(s, Tab::Team)),
        )
        .route(
            "/tickets",
            get(|State(s): State<AppState>| show(s, Tab::Tickets)),
        )
        .route(
            "/metriques",
            get(|State(s): State<AppState>| show(s, Tab::Metrics)),
        )
        .route(
            "/journal",
            get(|State(s): State<AppState>| show(s, Tab::Journal)),
        )
        .route(
            "/commandes",
            get(|State(s): State<AppState>| show(s, Tab::Commands)),
        )
        .route(
            "/mise-a-jour",
            get(|State(s): State<AppState>| show(s, Tab::Update)).post(start_update),
        )
        .route(
            "/modeles",
            get(|State(s): State<AppState>| show(s, Tab::Models)),
        )
        .route("/modeles/choisir", post(choose_model))
        .route(
            "/reglages",
            get(|State(s): State<AppState>| show(s, Tab::Settings)),
        )
        .route("/commande", post(run_command))
        .route("/commande/{id}", get(show_run))
        .route("/dossier", post(decide_dossier))
        .route("/nouveau", post(create))
        .route("/equipe/lancer", post(start_team))
        .route("/equipe/arreter", post(stop_team))
        .route_layer(middleware::from_fn_with_state(state.clone(), guard));
    Router::new()
        .route("/entrer", get(enter).post(enter_form))
        .merge(private)
        // Tout le reste est à Forgejo, derrière le même jeton.
        .fallback(forgejo)
        .with_state(state)
}

// ------------------------------------------------------------------ Forgejo

/// Taille maximale d'une requête envoyée à Forgejo (fichier déposé…).
const FORGEJO_BODY_LIMIT: usize = 64 << 20;

/// En-têtes propres à une connexion, à ne pas faire suivre. `Host` suit,
/// comme derrière tout proxy : Forgejo compare l'origine d'un formulaire
/// à l'hôte demandé.
fn hop_by_hop(name: &header::HeaderName) -> bool {
    matches!(
        name.as_str(),
        "connection"
            | "keep-alive"
            | "transfer-encoding"
            | "te"
            | "trailer"
            | "upgrade"
            | "proxy-connection"
            | "content-length"
    )
}

/// Même règle que [`same_origin`], sauf `Origin: null` : les pages de
/// Forgejo demandent `no-referrer`, et le navigateur envoie alors cette
/// origine vide avec chaque formulaire. Un autre site reste écarté par le
/// cookie `SameSite=Lax` (absent d'un POST venu d'ailleurs), par
/// `Sec-Fetch-Site` et par le jeton anti-CSRF de Forgejo.
fn forgejo_same_origin(headers: &HeaderMap) -> bool {
    let cross_site = headers
        .get("sec-fetch-site")
        .is_some_and(|v| v.as_bytes() == b"cross-site");
    let null_origin = headers
        .get(header::ORIGIN)
        .is_some_and(|v| v.as_bytes() == b"null");
    !cross_site && (null_origin || same_origin(headers))
}

/// Forgejo à travers la page : toute adresse qui n'est pas une page
/// d'Orchestratix (`/hugo/casse-briques`, `/user/login`, `/assets/…`) est
/// passée à Forgejo (`forgejo.url` de `config.toml`), avec les mêmes règles
/// d'accès que la page (jeton, même origine). Ainsi le téléphone ouvre
/// Forgejo par le VPN sans autre port ouvert, et Forgejo garde son adresse
/// locale (la CI ne dépend pas du VPN).
async fn forgejo(State(state): State<AppState>, request: Request) -> Response {
    let headers = request.headers();
    if !cookie_token(headers).is_some_and(|t| same_secret(t, &state.token)) {
        return (StatusCode::UNAUTHORIZED, Html(login_page(None))).into_response();
    }
    if request.method() != axum::http::Method::GET
        && request.method() != axum::http::Method::HEAD
        && !forgejo_same_origin(headers)
    {
        return (StatusCode::FORBIDDEN, "requête venue d'un autre site").into_response();
    }
    let base = state
        .forgejo_url
        .clone()
        .unwrap_or_else(|| settings().forgejo_url());
    let base = base.trim_end_matches('/').to_string();
    let target = format!(
        "{base}{}",
        request.uri().path_and_query().map_or("/", |p| p.as_str())
    );
    let (parts, body) = request.into_parts();
    let body = match axum::body::to_bytes(body, FORGEJO_BODY_LIMIT).await {
        Ok(b) => b,
        Err(_) => return (StatusCode::PAYLOAD_TOO_LARGE, "envoi trop gros").into_response(),
    };
    let mut ask = state.forgejo_http.request(parts.method, &target).body(body);
    for (name, value) in &parts.headers {
        if !hop_by_hop(name) {
            ask = ask.header(name, value);
        }
    }
    let answer = match ask.send().await {
        Ok(a) => a,
        Err(e) => {
            warn!("Forgejo injoignable ({base}) : {e}");
            return (
                StatusCode::BAD_GATEWAY,
                Html(page(
                    "Forgejo",
                    &format!(
                        "{}<main><p class=\"ko\">Forgejo ne répond pas ({}). Est-il démarré \
                         sur le PC ?</p></main>",
                        nav(None, 0),
                        escape(&base)
                    ),
                    None,
                )),
            )
                .into_response();
        }
    };
    let mut response = Response::builder().status(answer.status().as_u16());
    for (name, value) in answer.headers() {
        if hop_by_hop(name) {
            continue;
        }
        // Forgejo renvoie vers son adresse locale (ROOT_URL) : on garde le
        // chemin, le navigateur reste sur la page.
        if name == header::LOCATION
            && let Ok(location) = value.to_str()
            && let Some(path) = location.strip_prefix(&base)
        {
            let path = if path.is_empty() { "/" } else { path };
            if let Ok(v) = HeaderValue::from_str(path) {
                response = response.header(name, v);
                continue;
            }
        }
        response = response.header(name, value);
    }
    let bytes = answer.bytes().await.unwrap_or_default();
    response
        .body(axum::body::Body::from(bytes))
        .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
}

// ------------------------------------------------------------------ Accès

/// Page d'arrivée, après le jeton : Orchestratix ou Forgejo. Forgejo y
/// ramène aussi après sa connexion (il renvoie vers « / »).
async fn portal(State(state): State<AppState>) -> Response {
    let pending = tokio::task::spawn_blocking(move || {
        let store = Store::open(&state.base).ok()?;
        let questions = store
            .questions(None)
            .ok()?
            .iter()
            .filter(|q| q.answer.is_none())
            .count();
        let mut dossiers = 0;
        for kind in DossierKind::ALL {
            dossiers += orchestratix_agents::dossier::awaiting_conductor(&store, kind)
                .ok()?
                .len();
        }
        Some(questions + dossiers)
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(0);
    Html(portal_page(pending)).into_response()
}

fn portal_page(pending: usize) -> String {
    let waiting = match pending {
        0 => String::new(),
        n => format!(" <span class=\"badge\">{n}</span>"),
    };
    page(
        "Accès",
        &format!(
            "<main><h1>Orchestratix</h1>\
             <a class=\"choice\" href=\"{}\"><strong>Orchestratix{waiting}</strong>\
             <span class=\"muted\">Pilotage de l'équipe : projets, questions, tickets, \
             métriques, modèles, mise à jour</span></a>\
             <a class=\"choice\" href=\"/user/login?redirect_to=%2Fexplore%2Frepos\">\
             <strong>Forgejo</strong><span class=\"muted\">La forge : dépôts, code, \
             tickets et pull requests des agents (avec votre compte Forgejo)</span></a>\
             </main>",
            Tab::Home.path()
        ),
        None,
    )
}

/// Compare sans s'arrêter au premier caractère différent.
fn same_secret(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

fn cookie_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

/// Une requête qui vient d'un autre site (en-tête `Origin` étranger) est
/// refusée, en plus du cookie `SameSite=Lax`.
fn same_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok());
    let origin_host = origin.split_once("://").map(|(_, h)| h);
    host.is_some() && origin_host == host
}

async fn guard(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let allowed = cookie_token(headers).is_some_and(|t| same_secret(t, &state.token));
    if !allowed {
        return (StatusCode::UNAUTHORIZED, Html(login_page(None))).into_response();
    }
    if request.method() != axum::http::Method::GET && !same_origin(headers) {
        return (StatusCode::FORBIDDEN, "requête venue d'un autre site").into_response();
    }
    next.run(request).await
}

/// Page d'accès : le jeton se tape (ou se colle depuis le gestionnaire de
/// mots de passe du téléphone), sans avoir besoin du QR code.
fn login_page(error: Option<&str>) -> String {
    let error = error
        .map(|e| format!("<p class=\"ko\">{}</p>", escape(e)))
        .unwrap_or_default();
    page(
        "Accès",
        &format!(
            "<main><h1>Orchestratix</h1><section>{error}\
             <form method=\"post\" action=\"/entrer\">\
             <input type=\"hidden\" name=\"username\" value=\"orchestratix\" autocomplete=\"username\">\
             <label>Jeton d'accès<br><input type=\"password\" name=\"jeton\" required \
             autocomplete=\"current-password\" autocapitalize=\"off\"></label><br>\
             <button>Entrer</button></form>\
             <p class=\"muted\">Le jeton est ORCHESTRATIX_WEB_JETON dans \
             ~/.config/orchestratix/env sur le PC. Enregistrez-le dans le gestionnaire de \
             mots de passe du téléphone : l'accès reste ensuite valable un an.</p>\
             </section></main>"
        ),
        None,
    )
}

#[derive(Deserialize)]
struct EnterQuery {
    jeton: String,
}

async fn enter(State(state): State<AppState>, Query(q): Query<EnterQuery>) -> Response {
    let_in(&state, &q.jeton)
}

async fn enter_form(State(state): State<AppState>, Form(f): Form<EnterQuery>) -> Response {
    let_in(&state, &f.jeton)
}

/// Pose le cookie si le jeton est le bon.
fn let_in(state: &Shared, token: &str) -> Response {
    if !same_secret(token.trim(), &state.token) {
        warn!("page web : jeton refusé");
        return (
            StatusCode::FORBIDDEN,
            Html(login_page(Some("Jeton refusé."))),
        )
            .into_response();
    }
    let cookie = format!(
        "{COOKIE}={}; Path=/; HttpOnly; SameSite=Lax; Max-Age=31536000",
        state.token
    );
    let mut response = Redirect::to("/").into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        response.headers_mut().insert(header::SET_COOKIE, v);
    }
    response
}

// ------------------------------------------------------------------ Lecture

/// Onglets de la page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Home,
    Projects,
    Team,
    Tickets,
    Metrics,
    Journal,
    Commands,
    Models,
    Settings,
    Update,
}

impl Tab {
    const ALL: [Tab; 10] = [
        Tab::Home,
        Tab::Projects,
        Tab::Team,
        Tab::Tickets,
        Tab::Metrics,
        Tab::Journal,
        Tab::Commands,
        Tab::Models,
        Tab::Settings,
        Tab::Update,
    ];

    fn path(self) -> &'static str {
        match self {
            Tab::Home => "/accueil",
            Tab::Projects => "/projets",
            Tab::Team => "/equipe",
            Tab::Tickets => "/tickets",
            Tab::Metrics => "/metriques",
            Tab::Journal => "/journal",
            Tab::Commands => "/commandes",
            Tab::Models => "/modeles",
            Tab::Settings => "/reglages",
            Tab::Update => "/mise-a-jour",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Tab::Home => "Accueil",
            Tab::Projects => "Projets",
            Tab::Team => "Équipe",
            Tab::Tickets => "Tickets",
            Tab::Metrics => "Métriques",
            Tab::Journal => "Journal",
            Tab::Commands => "Commandes",
            Tab::Models => "Modèles",
            Tab::Settings => "Réglages",
            Tab::Update => "Mise à jour",
        }
    }
}

/// Ce que montrent les onglets, lu dans la base et sur la machine.
struct Board {
    snapshot: Snapshot,
    /// Questions sans réponse, avec le titre et le dépôt du ticket.
    questions: Vec<(Question, String, Option<String>)>,
    /// Dossiers (architecture, …) qui attendent le chef d'orchestre, avec le titre de
    /// l'objectif.
    dossiers: Vec<(Dossier, Ticket)>,
    tickets: Vec<Ticket>,
    metrics: Metrics,
    machine: MachineStats,
    repository: Option<String>,
    runs: Vec<(u64, String, Option<bool>)>,
    update: Option<(Progress, String)>,
    /// Lu seulement pour l'onglet des modèles.
    models: Option<ModelsView>,
    /// Lu seulement pour l'onglet des réglages : `config.toml`, ou l'erreur.
    settings: Option<Result<Settings, String>>,
    /// Lu seulement pour l'onglet des projets : les dépôts Forgejo, ou
    /// l'erreur.
    projects: Option<Result<Vec<ProjectView>, String>>,
}

/// Un projet : son dépôt Forgejo et ses tickets dans Orchestratix.
struct ProjectView {
    project: orchestratix_forgejo::Project,
    /// Tickets pas encore finis.
    open: usize,
    /// Tickets terminés.
    done: usize,
}

/// Lit les projets dans Forgejo (5 secondes au plus) et compte leurs
/// tickets dans la base.
async fn load_projects(launcher: &Launcher, base: PathBuf) -> Result<Vec<ProjectView>, String> {
    let url = settings().forgejo_url();
    let token = launcher.setting("ORCHESTRATIX_FORGEJO_TOKEN").ok_or(
        "jeton Forgejo inconnu (ORCHESTRATIX_FORGEJO_TOKEN dans ~/.config/orchestratix/env)",
    )?;
    let client = orchestratix_forgejo::ForgejoClient::new(&url, &token);
    let projects = match tokio::time::timeout(Duration::from_secs(5), client.projects()).await {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => return Err(format!("Forgejo ne répond pas ({url}) : {e}")),
        Err(_) => return Err(format!("Forgejo ne répond pas ({url}) en 5 secondes")),
    };
    let tickets = tokio::task::spawn_blocking(move || {
        Store::open(&base)
            .and_then(|s| s.tickets())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(projects
        .into_iter()
        .map(|project| {
            let mine = || {
                tickets
                    .iter()
                    .filter(|t| !t.goal && t.repository.as_deref() == Some(&project.full_name))
            };
            ProjectView {
                open: mine().filter(|t| !t.status().is_final()).count(),
                done: mine().filter(|t| t.status() == TicketStatus::Done).count(),
                project,
            }
        })
        .collect())
}

/// Ce que montre l'onglet des modèles.
struct ModelsView {
    /// Version d'Ollama, modèles installés et chargés, ou l'erreur.
    ollama: Result<(String, Vec<InstalledModel>, Vec<LoadedModel>), String>,
    /// Modèle de chaque rôle au prochain lancement de l'équipe.
    roles: Vec<RoleModel>,
    /// Le modèle principal (celui du développeur).
    main: String,
    /// Tokens de réflexion.
    thinking: u32,
    /// Fenêtre de contexte.
    context: u32,
}

/// Réglages de `config.toml`, relus à chaque usage. Illisibles : les
/// valeurs par défaut (l'onglet « Réglages » montre l'erreur).
fn settings() -> Settings {
    Settings::load().unwrap_or_else(|e| {
        warn!("réglages illisibles, valeurs par défaut : {e}");
        Settings::default()
    })
}

/// Interroge Ollama (3 secondes au plus : la page ne doit pas attendre un
/// serveur arrêté).
async fn load_models() -> ModelsView {
    let settings = settings();
    let url = settings.ollama_url();
    let client = OllamaClient::new(url.clone());
    let ask = async {
        tokio::try_join!(
            client.version(),
            client.installed_models(),
            client.loaded_models()
        )
    };
    let ollama = match tokio::time::timeout(Duration::from_secs(3), ask).await {
        Ok(Ok(found)) => Ok(found),
        Ok(Err(e)) => Err(format!("Ollama ne répond pas ({url}) : {e}")),
        Err(_) => Err(format!("Ollama ne répond pas ({url}) en 3 secondes")),
    };
    ModelsView {
        ollama,
        main: settings.model("developpeur"),
        roles: settings.role_models(),
        thinking: settings.thinking(),
        context: settings.context_tokens(),
    }
}

fn load_board(state: &Shared) -> Result<Board, String> {
    let store = Store::open(&state.base).map_err(|e| e.to_string())?;
    let snapshot = Snapshot::load(&store, state.launcher().current_repository().as_deref())
        .map_err(|e| e.to_string())?;
    let mut questions = Vec::new();
    for q in store.questions(None).map_err(|e| e.to_string())? {
        if q.answer.is_none() {
            let (goal, repo) = store
                .ticket(q.ticket)
                .map(|t| (format!("{} {}", t.reference(), t.title), t.repository))
                .unwrap_or_default();
            questions.push((q, goal, repo));
        }
    }
    let mut dossiers = Vec::new();
    for kind in DossierKind::ALL {
        for id in orchestratix_agents::dossier::awaiting_conductor(&store, kind)
            .map_err(|e| e.to_string())?
        {
            if let Some(d) = store.dossier(kind, id).map_err(|e| e.to_string())? {
                let goal = store.ticket(id).map_err(|e| e.to_string())?;
                dossiers.push((d, goal));
            }
        }
    }
    let repository = state.launcher().current_repository();
    // Seuls les tickets du projet en cours, comme l'équipe.
    let tickets = store
        .tickets()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|t| !matches!(t.status(), TicketStatus::Done | TicketStatus::Abandoned))
        .filter(|t| t.repository.is_none() || t.repository == repository)
        .collect();
    let metrics = metrics::compute(&store).map_err(|e| e.to_string())?;
    let machine = state
        .sampler
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .sample();
    let runs = state
        .runs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .rev()
        .map(|(id, r)| (*id, r.line.clone(), r.outcome()))
        .collect();
    Ok(Board {
        snapshot,
        questions,
        dossiers,
        tickets,
        metrics,
        machine,
        repository,
        runs,
        update: state.updater.as_ref().map(|u| (u.progress(), u.log_text())),
        models: None,
        settings: None,
        projects: None,
    })
}

async fn show(state: AppState, tab: Tab) -> Response {
    let models = if tab == Tab::Models {
        Some(load_models().await)
    } else {
        None
    };
    let projects = if tab == Tab::Projects {
        Some(load_projects(&state.launcher(), state.base.clone()).await)
    } else {
        None
    };
    let settings = (tab == Tab::Settings).then(|| Settings::load().map_err(|e| e.to_string()));
    let board = tokio::task::spawn_blocking(move || load_board(&state))
        .await
        .map_err(|e| e.to_string())
        .and_then(|b| b)
        .map(|b| Board {
            models,
            settings,
            projects,
            ..b
        });
    match board {
        Ok(board) => Html(render_tab(tab, &board)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Html(page(
                "Erreur",
                &format!("<main><p>Base illisible : {}</p></main>", escape(&e)),
                None,
            )),
        )
            .into_response(),
    }
}

// ------------------------------------------------------------------ Actions

impl Shared {
    /// Le lanceur, avec les réglages relus (`depot choisir` change le dépôt
    /// courant dans le fichier).
    fn launcher(&self) -> Launcher {
        let mut launcher = self.launcher.clone();
        launcher.reload_settings();
        launcher
    }

    fn launch(&self, label: &str, lines: &[String]) -> Result<u64, String> {
        let run = self.launcher().run_all(label, lines, || {})?;
        let id = {
            let mut next = self
                .next_run
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let id = *next;
            *next += 1;
            id
        };
        let mut runs = self
            .runs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        runs.push_back((id, run));
        while runs.len() > KEPT_RUNS {
            runs.pop_front();
        }
        info!(id, commande = label, "page web : commande lancée");
        Ok(id)
    }
}

fn error_page(message: &str) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Html(page(
            "Impossible",
            &format!(
                "<main><p class=\"ko\">{}</p><p><a href=\"/accueil\">Retour</a></p></main>",
                escape(message)
            ),
            None,
        )),
    )
        .into_response()
}

#[derive(Deserialize)]
struct CommandForm {
    ligne: String,
}

async fn run_command(State(state): State<AppState>, Form(f): Form<CommandForm>) -> Response {
    let line = f.ligne.trim();
    // Même règle que la fenêtre : l'équipe a ses propres boutons.
    if split_words(line).is_ok_and(|w| w.first().is_some_and(|w| w == "equipe")) {
        return error_page("pour l'équipe, utilisez les boutons « Lancer » et « Arrêter ».");
    }
    match state.launch(line, &[line.to_string()]) {
        Ok(id) => Redirect::to(&format!("/commande/{id}")).into_response(),
        Err(e) => error_page(&e),
    }
}

/// Mot entre guillemets pour [`split_words`], guillemets et antislashs
/// protégés.
fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[derive(Deserialize)]
struct DossierForm {
    /// Commande de la sorte de dossier, par exemple « architecture ».
    sorte: String,
    /// Numéro de l'objectif dans son projet.
    objectif: u64,
    /// Projet de l'objectif (`proprietaire/nom`) : le dossier n'est pas
    /// forcément celui du projet en cours.
    projet: String,
    /// « valider » ou « refuser ».
    decision: String,
    #[serde(default)]
    motif: String,
}

/// Ligne de commande de la décision du chef d'orchestre sur un dossier (architecture, …).
fn dossier_line(form: &DossierForm) -> Result<String, String> {
    let spec = DossierKind::ALL
        .into_iter()
        .map(orchestratix_agents::dossier::spec)
        .find(|s| s.command == form.sorte)
        .ok_or_else(|| format!("sorte de dossier inconnue : {}", form.sorte))?;
    match form.decision.as_str() {
        "valider" => Ok(format!(
            "{} valider {} --projet {}",
            spec.command,
            form.objectif,
            quote(&form.projet)
        )),
        "refuser" if form.motif.trim().is_empty() => Err(format!(
            "dites ce qui ne va pas, pour que {} puisse reprendre.",
            spec.author_name
        )),
        "refuser" => Ok(format!(
            "{} refuser {} --projet {} --motif {}",
            spec.command,
            form.objectif,
            quote(&form.projet),
            quote(form.motif.trim())
        )),
        other => Err(format!("décision inconnue : {other}")),
    }
}

async fn decide_dossier(State(state): State<AppState>, Form(f): Form<DossierForm>) -> Response {
    let line = match dossier_line(&f) {
        Ok(l) => l,
        Err(e) => return error_page(&e),
    };
    let label = format!("{} {} {}", f.sorte, f.decision, f.objectif);
    match state.launch(&label, &[line]) {
        Ok(id) => Redirect::to(&format!("/commande/{id}")).into_response(),
        Err(e) => error_page(&e),
    }
}

#[derive(Deserialize)]
struct NewForm {
    /// « objectif » ou « ticket ».
    genre: String,
    titre: String,
    #[serde(default)]
    description: String,
    /// Case « C'est un jeu » cochée (objectif seulement).
    #[serde(default)]
    jeu: Option<String>,
}

/// Ligne de commande d'un nouvel objectif (cadré par le chef de projet) ou
/// d'un nouveau ticket, sur le dépôt courant.
fn new_line(form: &NewForm, repository: Option<&str>) -> Result<String, String> {
    let title = form.titre.trim();
    if title.is_empty() {
        return Err("le titre est vide.".into());
    }
    let description = form.description.trim();
    match form.genre.as_str() {
        "objectif" => {
            let text = if description.is_empty() {
                title.to_string()
            } else {
                format!("{title}\n\n{description}")
            };
            let game = if form.jeu.is_some() { " --jeu" } else { "" };
            Ok(format!("objectif {}{game}", quote(&text)))
        }
        "ticket" => {
            let repository = repository
                .ok_or("aucun projet en cours : choisissez-en un dans l'onglet Projets.")?;
            Ok(format!(
                "ticket creer {} --depot {} --description {}",
                quote(title),
                quote(repository),
                quote(description)
            ))
        }
        other => Err(format!("genre inconnu : {other}")),
    }
}

async fn create(State(state): State<AppState>, Form(f): Form<NewForm>) -> Response {
    let launcher = state.launcher();
    let line = match new_line(&f, launcher.current_repository().as_deref()) {
        Ok(l) => l,
        Err(e) => return error_page(&e),
    };
    let label = format!("{} : {}", f.genre, f.titre.trim());
    match state.launch(&label, &[line]) {
        Ok(id) => Redirect::to(&format!("/commande/{id}")).into_response(),
        Err(e) => error_page(&e),
    }
}

#[derive(Deserialize)]
struct NewProjectForm {
    nom: String,
    #[serde(default)]
    indications: String,
    #[serde(default)]
    priorite: String,
}

/// Ligne de commande d'un nouveau projet. Les indications deviennent
/// l'objectif de départ, que le chef de projet cadre avec le chef d'orchestre.
fn new_project_line(form: &NewProjectForm) -> Result<String, String> {
    let name = form.nom.trim();
    if name.is_empty() {
        return Err("le nom du projet est vide.".into());
    }
    let priority = match form.priorite.trim() {
        "" => "normale",
        p @ ("basse" | "normale" | "haute" | "urgente") => p,
        other => return Err(format!("priorité inconnue : {other}")),
    };
    let mut line = format!("depot creer {} --priorite {priority}", quote(name));
    let goal = form.indications.trim();
    if !goal.is_empty() {
        let _ = write!(line, " --objectif {}", quote(goal));
    }
    Ok(line)
}

async fn new_project(State(state): State<AppState>, Form(f): Form<NewProjectForm>) -> Response {
    let line = match new_project_line(&f) {
        Ok(l) => l,
        Err(e) => return error_page(&e),
    };
    let label = format!("nouveau projet : {}", f.nom.trim());
    match state.launch(&label, &[line]) {
        Ok(id) => Redirect::to(&format!("/commande/{id}")).into_response(),
        Err(e) => error_page(&e),
    }
}

#[derive(Deserialize)]
struct ProjectForm {
    action: String,
    nom: String,
    #[serde(default)]
    confirmer: String,
}

/// Ligne de commande d'une action sur un projet existant. Effacer demande
/// le nom retapé à l'identique.
fn project_line(form: &ProjectForm) -> Result<String, String> {
    let name = form.nom.trim();
    let valid = name.split_once('/').is_some_and(|(o, n)| {
        !o.is_empty() && !n.is_empty() && !n.contains('/') && !name.contains(char::is_whitespace)
    });
    if !valid {
        return Err(format!(
            "projet « {name} » invalide : attendu proprietaire/nom"
        ));
    }
    let name = quote(name);
    match form.action.as_str() {
        a @ ("choisir" | "archiver" | "restaurer") => Ok(format!("depot {a} {name}")),
        "supprimer" if form.confirmer.trim() == form.nom.trim() => {
            Ok(format!("depot supprimer {name} --confirmer {name}"))
        }
        "supprimer" => Err("le nom retapé ne correspond pas : rien n'a été effacé.".into()),
        other => Err(format!("action inconnue : {other}")),
    }
}

async fn project_action(State(state): State<AppState>, Form(f): Form<ProjectForm>) -> Response {
    let line = match project_line(&f) {
        Ok(l) => l,
        Err(e) => return error_page(&e),
    };
    let label = format!("projet {} : {}", f.nom.trim(), f.action);
    match state.launch(&label, &[line]) {
        Ok(id) => Redirect::to(&format!("/commande/{id}")).into_response(),
        Err(e) => error_page(&e),
    }
}

#[derive(Deserialize)]
struct RemovalQuery {
    nom: String,
}

/// Retirer un projet : archiver (par défaut, réversible) ou effacer pour de
/// bon, après avoir retapé son nom.
async fn confirm_removal(Query(q): Query<RemovalQuery>) -> Response {
    let name = escape(q.nom.trim());
    let body = format!(
        "{}<main><h1>Retirer le projet {name}</h1>\
         <h2>Archiver</h2><section><p>Le dépôt Forgejo passe en lecture seule et l'équipe \
         arrête d'y travailler. Rien n'est effacé : vous pourrez le restaurer depuis \
         l'onglet Projets.</p>\
         <form method=\"post\" action=\"/projets\">\
         <input type=\"hidden\" name=\"nom\" value=\"{name}\">\
         <button name=\"action\" value=\"archiver\">Archiver {name}</button></form></section>\
         <h2>Supprimer définitivement</h2><section><p class=\"ko\">Efface le dépôt Forgejo \
         (code, tickets, PR) et abandonne ses tickets en cours. Impossible à annuler.</p>\
         <form method=\"post\" action=\"/projets\">\
         <input type=\"hidden\" name=\"nom\" value=\"{name}\">\
         <label>Retapez « {name} » pour confirmer\
         <input type=\"text\" name=\"confirmer\" required autocapitalize=\"off\" \
         autocomplete=\"off\"></label>\
         <button class=\"danger\" name=\"action\" value=\"supprimer\">Supprimer \
         définitivement</button></form></section>\
         <p><a href=\"/projets\">Annuler</a></p></main>",
        nav(Some(Tab::Projects), 0)
    );
    Html(page("Retirer un projet", &body, None)).into_response()
}

#[derive(Deserialize)]
struct ModelForm {
    #[serde(default)]
    modele: String,
    /// Vide : tous les rôles.
    #[serde(default)]
    role: String,
    /// Présent : le rôle reprend le modèle dont il hérite.
    #[serde(default)]
    defaut: Option<String>,
}

/// Ligne de commande `modele choisir`.
fn model_line(form: &ModelForm) -> Result<String, String> {
    let role = form.role.trim();
    if role.is_empty() {
        let model = form.modele.trim();
        if model.is_empty() {
            return Err("aucun modèle choisi.".into());
        }
        return Ok(format!("modele choisir {}", quote(model)));
    }
    if !MODEL_ROLES.iter().any(|r| r.name == role) {
        return Err(format!("rôle inconnu : {role}"));
    }
    if form.defaut.is_some() {
        return Ok(format!("modele choisir --role {role} --defaut"));
    }
    let model = form.modele.trim();
    if model.is_empty() {
        return Err("aucun modèle choisi.".into());
    }
    Ok(format!("modele choisir {} --role {role}", quote(model)))
}

async fn choose_model(State(state): State<AppState>, Form(f): Form<ModelForm>) -> Response {
    let line = match model_line(&f) {
        Ok(l) => l,
        Err(e) => return error_page(&e),
    };
    match state.launch(&line, std::slice::from_ref(&line)) {
        Ok(id) => Redirect::to(&format!("/commande/{id}")).into_response(),
        Err(e) => error_page(&e),
    }
}

async fn start_team(State(state): State<AppState>) -> Response {
    let log = state.base.with_file_name("equipe.log");
    match state.launcher().start_team(&log) {
        Ok(mut child) => {
            info!(pid = child.id(), "page web : équipe lancée");
            // Le démon attend la fin de l'équipe pour ne pas laisser de zombie.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            Redirect::to(Tab::Home.path()).into_response()
        }
        Err(e) => error_page(&e),
    }
}

async fn stop_team(State(state): State<AppState>) -> Response {
    let pid = Store::open(&state.base)
        .and_then(|s| s.team_status())
        .ok()
        .and_then(|s| s.pid)
        .filter(|pid| orchestratix_view::machine::process_alive(*pid));
    let Some(pid) = pid else {
        return error_page("l'équipe ne travaille pas.");
    };
    match interrupt(pid) {
        Ok(()) => {
            info!(pid, "page web : arrêt de l'équipe demandé");
            Redirect::to(Tab::Home.path()).into_response()
        }
        Err(e) => error_page(&e),
    }
}

async fn start_update(State(state): State<AppState>) -> Response {
    let Some(updater) = &state.updater else {
        return error_page("dossier des sources inconnu : relancez ./installer.sh sur le PC.");
    };
    match updater.start() {
        Ok(()) => {
            info!("page web : mise à jour lancée");
            Redirect::to("/mise-a-jour").into_response()
        }
        Err(e) => error_page(&e),
    }
}

async fn show_run(State(state): State<AppState>, Path(id): Path<u64>) -> Response {
    let found = state
        .runs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(n, _)| *n == id)
        .map(|(_, r)| {
            let output = r
                .output
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            (r.line.clone(), r.outcome(), output)
        });
    match found {
        Some((line, outcome, output)) => Html(render_run(&line, outcome, &output)).into_response(),
        None => error_page("cette commande n'est plus en mémoire."),
    }
}

// ------------------------------------------------------------------ Rendu

/// Échappe le texte pour le HTML.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

const STYLE: &str = "\
body{font-family:system-ui,sans-serif;margin:0;background:#16131f;color:#ece9f5;line-height:1.4}\
main{max-width:46rem;margin:auto;padding:1rem}\
h1{font-size:1.3rem;margin:.2rem 0 1rem}h2{font-size:1.05rem;margin:1.6rem 0 .5rem;color:#c9b8ff}\
section{background:#221d30;border-radius:.6rem;padding:.8rem 1rem;margin-bottom:1rem}\
a{color:#b9a4ff}.muted{color:#9a93ad}.ok{color:#7fd48a}.ko{color:#ff8a8a}.wait{color:#f2c46d}\
ul{padding-left:1.1rem;margin:.3rem 0}li{margin:.25rem 0}\
input,textarea,button,select{font:inherit;border-radius:.4rem;border:1px solid #4a4160;background:#16131f;color:inherit;padding:.5rem}\
textarea,input[type=text]{width:100%;box-sizing:border-box}\
button{background:#5b3fc4;border-color:#5b3fc4;cursor:pointer;margin-top:.4rem}\
button.danger{background:#7a2b3a;border-color:#7a2b3a}\
.q{border-left:3px solid #c9b8ff;padding-left:.7rem;margin:.8rem 0}\
pre{white-space:pre-wrap;word-break:break-word;background:#0f0d16;padding:.7rem;border-radius:.4rem;font-size:.85rem}\
.row{display:flex;gap:.5rem;align-items:center;flex-wrap:wrap}\
nav{position:sticky;top:0;z-index:1;display:flex;flex-wrap:wrap;gap:.3rem;\
background:#0f0d16;padding:.5rem;border-bottom:1px solid #2e2840}\
nav a{padding:.45rem .7rem;border-radius:.4rem;text-decoration:none;color:#c9c2db}\
nav a.on{background:#5b3fc4;color:#fff}\
.badge{background:#e9d5ff;color:#2e1f4d;border-radius:1rem;padding:0 .4rem;font-size:.8rem;font-weight:bold}\
table{border-collapse:collapse;width:100%}th,td{text-align:left;padding:.35rem .2rem;border-bottom:1px solid #2e2840;vertical-align:top}\
th{font-weight:normal;color:#9a93ad;width:55%}\
.project{margin:0 0 .6rem;font-size:.9rem}\
.choice{display:block;background:#221d30;border-radius:.6rem;padding:1.2rem 1rem;\
margin-bottom:1rem;text-decoration:none;color:inherit;border:1px solid #4a4160}\
.choice strong{display:block;font-size:1.2rem;color:#c9b8ff;margin-bottom:.3rem}";

/// Page complète ; `refresh` : secondes avant rechargement automatique.
fn page(title: &str, body: &str, refresh: Option<u32>) -> String {
    let refresh = refresh
        .map(|s| format!("<meta http-equiv=\"refresh\" content=\"{s}\">"))
        .unwrap_or_default();
    format!(
        "<!DOCTYPE html><html lang=\"fr\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"referrer\" content=\"same-origin\">{refresh}\
         <title>{} · Orchestratix</title><style>{STYLE}</style></head>\
         <body>{body}</body></html>",
        escape(title)
    )
}

fn verdict_class(v: CiVerdict) -> &'static str {
    match v {
        CiVerdict::Success => "ok",
        CiVerdict::Failure => "ko",
        _ => "wait",
    }
}

/// Barre des onglets ; le nombre de questions en attente s'affiche sur
/// l'accueil.
fn nav(current: Option<Tab>, questions: usize) -> String {
    let mut b = String::from("<nav>");
    for tab in Tab::ALL {
        let class = if Some(tab) == current {
            " class=\"on\""
        } else {
            ""
        };
        let badge = if tab == Tab::Home && questions > 0 {
            format!(" <span class=\"badge\">{questions}</span>")
        } else {
            String::new()
        };
        let _ = write!(
            b,
            "<a href=\"{}\"{class}>{}{badge}</a>",
            tab.path(),
            tab.label()
        );
    }
    b.push_str("<a href=\"/user/login?redirect_to=%2Fexplore%2Frepos\">Forgejo</a></nav>");
    b
}

fn render_tab(tab: Tab, board: &Board) -> String {
    let mut b = nav(Some(tab), board.questions.len() + board.dossiers.len());
    b.push_str("<main>");
    current_project(&mut b, board);
    match tab {
        Tab::Home => home_tab(&mut b, board),
        Tab::Projects => projects_tab(&mut b, board),
        Tab::Team => team_tab(&mut b, board),
        Tab::Tickets => tickets_tab(&mut b, board),
        Tab::Metrics => metrics_tab(&mut b, board),
        Tab::Journal => journal_tab(&mut b, board),
        Tab::Commands => commands_tab(&mut b, board),
        Tab::Models => models_tab(&mut b, board),
        Tab::Settings => settings_tab(&mut b, board),
        Tab::Update => update_tab(&mut b, board),
    }
    let _ = write!(
        b,
        "<p class=\"muted\"><a href=\"{}\">Rafraîchir</a></p></main>",
        tab.path()
    );
    // L'onglet de la mise à jour se recharge tant qu'elle tourne.
    let refresh =
        (tab == Tab::Update && matches!(board.update, Some((Progress::Running, _)))).then_some(3);
    page(tab.label(), &b, refresh)
}

/// Projet sur lequel l'équipe travaille, en tête de chaque onglet.
fn current_project(b: &mut String, board: &Board) {
    match &board.repository {
        Some(r) => {
            let _ = write!(
                b,
                "<p class=\"project\">Projet en cours : <a href=\"/projets\">{}</a> · \
                 <a href=\"/{}\" target=\"_blank\">dans Forgejo</a></p>",
                escape(r),
                escape(r)
            );
        }
        None => b.push_str(
            "<p class=\"project ko\">Aucun projet en cours : l'équipe attend. \
             <a href=\"/projets\">Choisir ou créer un projet</a></p>",
        ),
    }
}

/// Encode un paramètre d'adresse (`hugo/jeu` → `hugo%2Fjeu`).
fn url_encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

fn projects_tab(b: &mut String, board: &Board) {
    b.push_str("<h1>Projets</h1>");
    let projects = match &board.projects {
        Some(Ok(p)) => p.as_slice(),
        Some(Err(e)) => {
            let _ = write!(b, "<section><p class=\"ko\">{}</p></section>", escape(e));
            &[]
        }
        None => &[],
    };
    let current = board.repository.as_deref();
    let counts = |p: &ProjectView| format!("{} ticket(s) ouvert(s), {} terminé(s)", p.open, p.done);
    let description = |p: &ProjectView| {
        if p.project.description.is_empty() {
            String::new()
        } else {
            format!("<br>{}", escape(&p.project.description))
        }
    };
    if let Some(p) = projects
        .iter()
        .find(|p| Some(p.project.full_name.as_str()) == current)
    {
        let name = escape(&p.project.full_name);
        let _ = write!(
            b,
            "<h2>En cours</h2><section><strong><a href=\"/{name}\" target=\"_blank\">\
             {name}</a></strong>{}<br><span class=\"muted\">{}</span></section>",
            description(p),
            counts(p)
        );
    }
    let others: Vec<&ProjectView> = projects
        .iter()
        .filter(|p| !p.project.archived && Some(p.project.full_name.as_str()) != current)
        .collect();
    if !others.is_empty() {
        b.push_str("<h2>Autres projets</h2><section>");
        for p in others {
            let name = escape(&p.project.full_name);
            let _ = write!(
                b,
                "<div class=\"q\"><strong><a href=\"/{name}\" target=\"_blank\">{name}</a>\
                 </strong>{}\
                 <br><span class=\"muted\">{}</span><div class=\"row\">\
                 <form method=\"post\" action=\"/projets\">\
                 <input type=\"hidden\" name=\"nom\" value=\"{name}\">\
                 <button name=\"action\" value=\"choisir\">Travailler sur ce projet</button>\
                 </form><a href=\"/projets/retirer?nom={}\">Archiver ou supprimer…</a>\
                 </div></div>",
                description(p),
                counts(p),
                url_encode(&p.project.full_name)
            );
        }
        b.push_str("</section>");
    }
    if let Some(name) = current {
        let _ = write!(
            b,
            "<p class=\"muted\"><a href=\"/projets/retirer?nom={}\">Archiver ou supprimer \
             le projet en cours…</a></p>",
            url_encode(name)
        );
    }
    b.push_str(
        "<h2>Nouveau projet</h2><section>\
         <form method=\"post\" action=\"/projets/nouveau\">\
         <input type=\"text\" name=\"nom\" required autocapitalize=\"off\" \
         autocomplete=\"off\" placeholder=\"Nom du dépôt (lettres, chiffres, - _ .)\">\
         <textarea name=\"indications\" rows=\"5\" placeholder=\"Indications pour le chef \
         de projet : le jeu ou logiciel voulu, ce qui compte pour vous, les contraintes…\">\
         </textarea><div class=\"row\"><label>Priorité <select name=\"priorite\">\
         <option value=\"basse\">basse</option>\
         <option value=\"normale\" selected>normale</option>\
         <option value=\"haute\">haute</option>\
         <option value=\"urgente\">urgente</option></select></label></div>\
         <button>Créer le projet</button></form>\
         <p class=\"muted\">Crée un dépôt Forgejo privé prêt pour les agents (projet Godot \
         vide, tests en CI) avec son propre suivi de tickets, et en fait le projet en cours. \
         Les indications deviennent l'objectif de départ : le chef de projet le cadre et vous \
         pose ses questions.</p></section>",
    );
    let archived: Vec<&ProjectView> = projects.iter().filter(|p| p.project.archived).collect();
    if !archived.is_empty() {
        b.push_str("<h2>Archivés</h2><section>");
        for p in archived {
            let name = escape(&p.project.full_name);
            let _ = write!(
                b,
                "<div class=\"row\"><span>{name} <span class=\"muted\">{}</span></span>\
                 <form method=\"post\" action=\"/projets\">\
                 <input type=\"hidden\" name=\"nom\" value=\"{name}\">\
                 <button name=\"action\" value=\"restaurer\">Restaurer</button></form></div>",
                counts(p)
            );
        }
        b.push_str("</section>");
    }
}

/// Équipe au travail ou arrêtée, avec le bouton qui va avec.
fn team_banner(b: &mut String, board: &Board) {
    let t = &board.snapshot.team;
    let state = match (&t.running, &t.since) {
        (true, Some(since)) => format!("<span class=\"ok\">au travail</span> depuis {since}"),
        (true, None) => "<span class=\"ok\">au travail</span>".into(),
        (false, _) => "<span class=\"muted\">arrêtée</span>".into(),
    };
    let _ = write!(b, "<div class=\"row\"><span>Équipe {state}</span>");
    if t.running {
        b.push_str(
            "<form method=\"post\" action=\"/equipe/arreter\">\
             <button class=\"danger\">Arrêter l'équipe</button></form>",
        );
    } else {
        b.push_str(
            "<form method=\"post\" action=\"/equipe/lancer\">\
             <button>Lancer l'équipe</button></form>",
        );
    }
    b.push_str("</div>");
}

fn home_tab(b: &mut String, board: &Board) {
    let s = &board.snapshot;
    b.push_str("<h1>Orchestratix</h1><section>");
    team_banner(b, board);
    let _ = write!(
        b,
        "<p class=\"muted\">Tâches : {} à faire, {} en cours, {} bloquée(s), {} terminée(s). \
         Ordres en attente : {}.</p></section>",
        s.tickets.todo,
        s.tickets.in_progress,
        s.tickets.blocked,
        s.tickets.done,
        s.orders.len()
    );

    // Les questions : c'est ce qui attend le chef d'orchestre.
    if board.questions.is_empty() {
        b.push_str("<h2>Questions des agents</h2><section><p class=\"muted\">Aucune question en attente.</p></section>");
    } else {
        let _ = write!(
            b,
            "<h2>{} question(s) des agents</h2><section>",
            board.questions.len()
        );
        b.push_str(
            "<p class=\"muted\">Chaque question est un ticket Forgejo qui vous est assigné \
             (étiquette « question ») : répondez-y en commentaire, la réponse est transmise à \
             l'agent. L'équipe continue le reste en attendant.</p>",
        );
        for (q, goal, repo) in &board.questions {
            // Forgejo est servi par cette même page (même origine).
            let link = match (repo, q.issue) {
                (Some(r), Some(n)) => format!(
                    "<a href=\"/{}/issues/{n}\">Répondre dans Forgejo (#{n})</a>",
                    escape(r)
                ),
                _ => "<span class=\"muted\">Publiée dans Forgejo à la prochaine \
                      synchronisation</span>"
                    .to_string(),
            };
            let _ = write!(
                b,
                "<div class=\"q\"><div class=\"muted\">{} · objectif {} · tour {}</div>\
                 <p>{}</p><p>{link}</p></div>",
                q.asked_by.title().to_lowercase(),
                escape(goal),
                q.round,
                escape(&q.text),
            );
        }
        b.push_str("</section>");
    }

    // Les dossiers (architecture, …) approuvés par le chef de projet
    // attendent aussi le chef d'orchestre : la suite de l'objectif attend sa décision.
    for (a, goal) in &board.dossiers {
        let spec = orchestratix_agents::dossier::spec(a.kind);
        let pr = a
            .pull_request
            .map(|n| format!(" (PR n° {n} dans Forgejo)"))
            .unwrap_or_default();
        let _ = write!(
            b,
            "<h2>{} à valider</h2><section><div class=\"q\">\
             <div class=\"muted\">objectif {} {} · {}{}</div>\
             <details><summary>Lire le document</summary><pre>{}</pre></details>\
             <form method=\"post\" action=\"/dossier\">\
             <input type=\"hidden\" name=\"sorte\" value=\"{}\">\
             <input type=\"hidden\" name=\"objectif\" value=\"{}\">\
             <input type=\"hidden\" name=\"projet\" value=\"{}\">\
             <button name=\"decision\" value=\"valider\">Valider</button></form>\
             <form method=\"post\" action=\"/dossier\">\
             <input type=\"hidden\" name=\"sorte\" value=\"{}\">\
             <input type=\"hidden\" name=\"objectif\" value=\"{}\">\
             <input type=\"hidden\" name=\"projet\" value=\"{}\">\
             <textarea name=\"motif\" rows=\"3\" placeholder=\"Ce qui ne va pas\" required></textarea>\
             <button name=\"decision\" value=\"refuser\">Refuser</button></form></div></section>",
            spec.title,
            goal.reference(),
            escape(&goal.title),
            escape(&a.repository),
            pr,
            escape(&a.content),
            spec.command,
            goal.number,
            escape(&a.repository),
            spec.command,
            goal.number,
            escape(&a.repository)
        );
    }

    if !s.feed.is_empty() {
        b.push_str("<h2>Dernières nouvelles</h2><section><ul>");
        feed_items(b, &s.feed[..s.feed.len().min(5)]);
        b.push_str("</ul><p><a href=\"/journal\">Tout le journal</a></p></section>");
    }
}

fn team_tab(b: &mut String, board: &Board) {
    let t = &board.snapshot.team;
    b.push_str("<h1>Équipe</h1><section>");
    team_banner(b, board);
    let gpu = if t.gpu_busy {
        "le modèle génère"
    } else {
        "libre"
    };
    let model = t
        .model
        .as_deref()
        .map(escape)
        .unwrap_or_else(|| "aucun modèle utilisé".into());
    let speed = t
        .tokens_per_second
        .map(|s| format!(" · {s:.1} tokens/s au dernier appel"))
        .unwrap_or_default();
    let _ = write!(
        b,
        "<p>Carte graphique : {gpu}, {} appel(s) en attente<br>\
         <span class=\"muted\">{model}{speed}</span></p><ul>",
        t.gpu_waiting
    );
    for a in &board.snapshot.agents {
        let class = match a.state {
            AgentState::Busy(_) => "ok",
            AgentState::Waiting(_) => "wait",
            AgentState::Free => "muted",
        };
        let _ = write!(
            b,
            "<li><strong>{}</strong> : <span class=\"{class}\">{}</span></li>",
            escape(&a.role.to_string()),
            escape(&a.state.summary())
        );
    }
    b.push_str("</ul></section><h2>Machine</h2><section>");
    let _ = write!(b, "<p>{}</p>", escape(&board.machine.summary()));
    if let Some(p) = &board.machine.power {
        let _ = write!(
            b,
            "<p class=\"muted\">Électricité : {}</p>",
            escape(&p.summary())
        );
    }
    b.push_str("</section>");
}

fn tickets_tab(b: &mut String, board: &Board) {
    let s = &board.snapshot;
    b.push_str(
        "<h1>Tickets</h1><h2>Nouvel objectif ou ticket</h2><section>\
         <form method=\"post\" action=\"/nouveau\">\
         <div class=\"row\"><label><input type=\"radio\" name=\"genre\" value=\"objectif\" checked> \
         Objectif (le chef de projet le cadre et vous pose ses questions)</label>\
         <label><input type=\"radio\" name=\"genre\" value=\"ticket\"> Ticket direct</label></div>\
         <input type=\"text\" name=\"titre\" required placeholder=\"Titre\">\
         <textarea name=\"description\" rows=\"3\" placeholder=\"Détails (facultatif)\"></textarea>\
         <div class=\"row\"><label><input type=\"checkbox\" name=\"jeu\" value=\"oui\"> \
         C'est un jeu : le game designer écrit d'abord le document de game design \
         (automatique pour un dépôt Godot)</label></div>\
         <button>Créer</button></form>",
    );
    b.push_str("</section>");

    if !s.orders.is_empty() {
        b.push_str("<h2>Ordres en attente</h2><section><ul>");
        for o in &s.orders {
            let _ = write!(
                b,
                "<li>{} · {} <span class=\"muted\">{}</span></li>",
                o.id,
                escape(&o.label),
                o.status.label()
            );
        }
        b.push_str("</ul></section>");
    }

    b.push_str("<h2>Tickets ouverts</h2><section>");
    if board.tickets.is_empty() {
        b.push_str("<p class=\"muted\">Aucun ticket ouvert.</p>");
    } else {
        b.push_str("<ul>");
        for t in &board.tickets {
            let status = t.status();
            let class = match status {
                TicketStatus::Blocked => "ko",
                TicketStatus::InProgress | TicketStatus::InReview => "ok",
                _ => "muted",
            };
            let pr = t
                .pull_request
                .map(|n| format!(" · PR {n}"))
                .unwrap_or_default();
            let kind = if t.goal { "objectif " } else { "" };
            let _ = write!(
                b,
                "<li>{} {kind}{} <span class=\"{class}\">{}</span><span class=\"muted\">{pr}</span></li>",
                t.reference(),
                escape(&t.title),
                status.label()
            );
        }
        b.push_str("</ul>");
    }
    b.push_str("</section>");

    if !s.ci.is_empty() {
        b.push_str("<h2>Intégration continue</h2><section><ul>");
        for r in &s.ci {
            let _ = write!(
                b,
                "<li><span class=\"{}\">{}</span> {} <span class=\"muted\">{} · {}</span></li>",
                verdict_class(r.state),
                r.state.label(),
                escape(&ci_name(r)),
                escape(&r.repository),
                escape(&r.time)
            );
        }
        b.push_str("</ul></section>");
    }
}

/// « 75 % (3/4) », ou « — » sans données.
fn ratio((a, b): (usize, usize)) -> String {
    match (a * 100 + b / 2).checked_div(b) {
        Some(pct) => format!("{pct} % ({a}/{b})"),
        None => "—".into(),
    }
}

fn metrics_tab(b: &mut String, board: &Board) {
    let m = &board.metrics;
    let s = &board.snapshot;
    let tickets = m
        .by_status
        .iter()
        .filter(|(_, n)| *n > 0)
        .map(|(st, n)| format!("{n} {}", st.label().to_lowercase()))
        .collect::<Vec<_>>()
        .join(", ");
    let lead = m
        .average_lead_time_secs
        .map(metrics::human_duration)
        .unwrap_or_else(|| "—".into());
    let rows = [
        ("Objectifs atteints", format!("{}/{}", m.goals.0, m.goals.1)),
        (
            "Tickets",
            if tickets.is_empty() {
                "—".into()
            } else {
                tickets
            },
        ),
        ("Délai moyen d'un ticket", lead),
        (
            "Approuvés en 1re relecture",
            ratio(m.first_review_approvals),
        ),
        ("Échecs de la CI", ratio(m.ci_failures)),
        ("Tickets passés par Bloqué", m.blocked_once.to_string()),
        (
            "Interventions du chef de projet",
            format!("{} relance(s), {} redécoupage(s)", m.restarts, m.splits),
        ),
        (
            "Questions en dev et en test (spécifications à améliorer)",
            m.work_questions.to_string(),
        ),
        (
            "Exigences conformes",
            format!("{}/{}", s.requirements.compliant, s.requirements.total),
        ),
    ];
    b.push_str("<h1>Métriques</h1><section><table>");
    for (name, value) in rows {
        let _ = write!(b, "<tr><th>{name}</th><td>{}</td></tr>", escape(&value));
    }
    b.push_str("</table></section><h2>Électricité (estimation)</h2><section><table>");
    let kwh = |wh: Option<f64>| {
        wh.map(orchestratix_view::machine::energy_label)
            .unwrap_or_else(|| "—".into())
    };
    let _ = write!(
        b,
        "<tr><th>Séance en cours ou dernière</th><td>{}</td></tr>\
         <tr><th>Total</th><td>{}</td></tr></table></section>",
        kwh(s.team.energy_wh),
        kwh(s.team.total_energy_wh)
    );
}

fn feed_items(b: &mut String, feed: &[orchestratix_store::FeedItem]) {
    for f in feed {
        let _ = write!(
            b,
            "<li><span class=\"muted\">{} · {} {}</span><br>{}</li>",
            escape(&f.time),
            f.reference(),
            escape(&f.title),
            escape(&f.note)
        );
    }
}

fn journal_tab(b: &mut String, board: &Board) {
    b.push_str("<h1>Journal</h1><section>");
    if board.snapshot.feed.is_empty() {
        b.push_str("<p class=\"muted\">Rien pour l'instant.</p>");
    } else {
        b.push_str("<ul>");
        feed_items(b, &board.snapshot.feed);
        b.push_str("</ul>");
    }
    b.push_str("</section>");
}

fn commands_tab(b: &mut String, board: &Board) {
    b.push_str(
        "<h1>Commandes</h1><section>\
         <form method=\"post\" action=\"/commande\">\
         <input type=\"text\" name=\"ligne\" list=\"commandes\" required \
         autocapitalize=\"off\" autocomplete=\"off\" placeholder=\"travailler 12, metriques…\">\
         <button>Envoyer</button><datalist id=\"commandes\">",
    );
    for (cmd, what) in COMMANDS {
        let _ = write!(
            b,
            "<option value=\"{}\">{}</option>",
            escape(cmd),
            escape(what)
        );
    }
    b.push_str(
        "</datalist></form><p class=\"muted\">Mêmes commandes que dans le terminal, sans \
         « orchestratix ». Si l'équipe travaille, une commande d'agent devient un ordre \
         qui passe juste après l'étape en cours.</p></section>",
    );
    if !board.runs.is_empty() {
        b.push_str("<h2>Dernières commandes</h2><section><ul>");
        for (id, line, outcome) in &board.runs {
            let (class, label) = match outcome {
                None => ("wait", "en cours"),
                Some(true) => ("ok", "réussie"),
                Some(false) => ("ko", "échouée"),
            };
            let _ = write!(
                b,
                "<li><a href=\"/commande/{id}\">{}</a> <span class=\"{class}\">{label}</span></li>",
                escape(line)
            );
        }
        b.push_str("</ul></section>");
    }
}

fn gib(bytes: u64) -> String {
    format!("{:.1} Go", bytes as f64 / 1_073_741_824.0)
}

fn models_tab(b: &mut String, board: &Board) {
    b.push_str("<h1>Modèles</h1>");
    let Some(view) = &board.models else {
        b.push_str("<section><p class=\"muted\">Non lu.</p></section>");
        return;
    };
    let installed: &[InstalledModel] = match &view.ollama {
        Ok((_, installed, _)) => installed,
        Err(_) => &[],
    };
    if board.snapshot.team.running {
        b.push_str(
            "<section><p class=\"wait\">L'équipe travaille avec les modèles de son lancement : \
             un nouveau choix compte quand elle est arrêtée puis relancée.</p></section>",
        );
    }
    // Choix du modèle de tous les agents.
    b.push_str("<h2>Modèle des agents</h2><section>");
    if installed.is_empty() {
        b.push_str("<p class=\"muted\">Liste des modèles indisponible.</p>");
    } else {
        b.push_str(
            "<form method=\"post\" action=\"/modeles/choisir\" class=\"row\">\
             <select name=\"modele\">",
        );
        model_options(b, installed, &view.main);
        b.push_str(
            "</select><button>Pour tous les agents</button></form>\
             <p class=\"muted\">Les choix faits par rôle ci-dessous sont alors effacés.</p>",
        );
    }
    b.push_str("<table>");
    for RoleModel { role, model, own } in &view.roles {
        let (name, label) = (role.name, role.label);
        let missing = !installed.is_empty() && !installed.iter().any(|m| &m.name == model);
        let _ = write!(b, "<tr><th>{label}</th><td>{}", escape(model));
        if missing {
            b.push_str(" <span class=\"ko\">non installé</span>");
        }
        if *own {
            let _ = write!(
                b,
                " <span class=\"muted\">(choisi pour ce rôle)</span>\
                 <form method=\"post\" action=\"/modeles/choisir\">\
                 <input type=\"hidden\" name=\"role\" value=\"{name}\">\
                 <input type=\"hidden\" name=\"defaut\" value=\"1\">\
                 <button>Comme les autres</button></form>"
            );
        }
        b.push_str("</td></tr>");
    }
    b.push_str("</table>");
    if !installed.is_empty() {
        b.push_str(
            "<form method=\"post\" action=\"/modeles/choisir\" class=\"row\">\
             <select name=\"role\">",
        );
        for role in MODEL_ROLES {
            let _ = write!(b, "<option value=\"{}\">{}</option>", role.name, role.label);
        }
        b.push_str("</select><select name=\"modele\">");
        model_options(b, installed, &view.main);
        b.push_str(
            "</select><button>Pour ce rôle seulement</button></form>\
             <p class=\"muted\">Un modèle différent par rôle oblige Ollama à recharger \
             le modèle à chaque changement de rôle (20 à 60 s) : deux gros modèles ne \
             tiennent pas ensemble en mémoire.</p>",
        );
    }
    b.push_str("</section>");
    // Réglages et état d'Ollama.
    b.push_str("<h2>Réglages</h2><section><table>");
    let _ = write!(
        b,
        "<tr><th>Réflexion (modeles.reflexion)</th><td>{} tokens</td></tr>\
         <tr><th>Contexte (modeles.contexte)</th><td>{} tokens (+ réflexion)</td></tr>",
        view.thinking, view.context
    );
    if let Ok((version, ..)) = &view.ollama {
        let _ = write!(b, "<tr><th>Ollama</th><td>{}</td></tr>", escape(version));
    }
    b.push_str(
        "</table><p class=\"muted\">Tous les réglages : onglet \
         <a href=\"/reglages\">Réglages</a>.</p></section>",
    );
    b.push_str("<h2>Installés dans Ollama</h2><section>");
    match &view.ollama {
        Err(e) => {
            let _ = write!(b, "<p class=\"ko\">{}</p>", escape(e));
        }
        Ok((_, installed, _)) if installed.is_empty() => {
            b.push_str("<p class=\"muted\">Aucun modèle installé.</p>");
        }
        Ok((_, installed, loaded)) => {
            b.push_str("<table>");
            for m in installed {
                let details: Vec<String> = [
                    gib(m.size),
                    m.parameter_size.clone(),
                    m.quantization.clone(),
                ]
                .into_iter()
                .filter(|d| !d.is_empty())
                .collect();
                let _ = write!(
                    b,
                    "<tr><th>{}</th><td>{}",
                    escape(&m.name),
                    escape(&details.join(" · "))
                );
                if let Some(l) = loaded.iter().find(|l| l.name == m.name) {
                    let ram = l.size.saturating_sub(l.size_vram);
                    let _ = write!(
                        b,
                        "<br><span class=\"ok\">chargé</span> : {} en VRAM, {} en mémoire vive",
                        gib(l.size_vram),
                        gib(ram)
                    );
                    if l.context_length > 0 {
                        let _ = write!(b, ", contexte {} tokens", l.context_length);
                    }
                }
                b.push_str("</td></tr>");
            }
            let _ = write!(
                b,
                "</table><p class=\"muted\">Ollama ne compte pas toujours les poids lus \
                 directement depuis le disque. Relevé réel de la machine : {}</p>",
                escape(&board.machine.summary())
            );
        }
    }
    b.push_str("</section>");
}

fn settings_tab(b: &mut String, board: &Board) {
    b.push_str("<h1>Réglages</h1>");
    let settings = match &board.settings {
        None => {
            b.push_str("<section><p class=\"muted\">Non lu.</p></section>");
            return;
        }
        Some(Err(e)) => {
            let _ = write!(
                b,
                "<section><p class=\"ko\">{}</p><p class=\"muted\">Les valeurs par \
                 défaut s'appliquent tant que le fichier n'est pas corrigé.</p></section>",
                escape(e)
            );
            return;
        }
        Some(Ok(s)) => s,
    };
    b.push_str("<section>");
    if let Some(path) = settings.path() {
        let _ = write!(
            b,
            "<p>Fichier : <code>{}</code>{}</p>",
            escape(&path.display().to_string()),
            if path.exists() {
                ""
            } else {
                " (absent : valeurs par défaut)"
            }
        );
    }
    b.push_str(
        "<p class=\"muted\">Pour changer une valeur : <code>orchestratix config modifier \
         CLE VALEUR</code> (onglet Commandes), ou le fichier lui-même. Les modèles se \
         choisissent dans l'onglet <a href=\"/modeles\">Modèles</a>. Les jetons restent \
         dans <code>~/.config/orchestratix/env</code>.</p><table>",
    );
    for e in settings.entries() {
        let value = if e.value.is_empty() {
            "<span class=\"muted\">(vide)</span>".to_string()
        } else {
            escape(&e.value)
        };
        let changed = if e.changed() {
            format!(
                " <span class=\"wait\">(défaut : {})</span>",
                if e.default.is_empty() {
                    "vide".to_string()
                } else {
                    escape(&e.default)
                }
            )
        } else {
            String::new()
        };
        let _ = write!(
            b,
            "<tr><th>{}</th><td>{value}{changed}<br><span class=\"muted\">{}</span></td></tr>",
            escape(&e.key),
            escape(&e.help)
        );
    }
    b.push_str("</table>");
    let unknown = settings.unknown_keys();
    if !unknown.is_empty() {
        let _ = write!(
            b,
            "<p class=\"ko\">Clés inconnues, ignorées : {}</p>",
            escape(&unknown.join(", "))
        );
    }
    b.push_str("</section>");
}

/// Options d'une liste de modèles, `current` présélectionné.
fn model_options(b: &mut String, installed: &[InstalledModel], current: &str) {
    for m in installed {
        let selected = if m.name == current { " selected" } else { "" };
        let _ = write!(
            b,
            "<option value=\"{0}\"{selected}>{0}</option>",
            escape(&m.name)
        );
    }
}

fn update_tab(b: &mut String, board: &Board) {
    b.push_str("<h1>Mise à jour d'Orchestratix</h1><section>");
    let Some((progress, log)) = &board.update else {
        b.push_str(
            "<p class=\"ko\">Dossier des sources inconnu : relancez ./installer.sh sur le PC.</p>\
             </section>",
        );
        return;
    };
    if *progress != Progress::Running {
        b.push_str(
            "<form method=\"post\" action=\"/mise-a-jour\">\
             <button>Mettre à jour</button></form>",
        );
    }
    b.push_str(
        "<p class=\"muted\">Récupère la dernière version (git pull sur main), recompile et \
         redémarre ce service. L'équipe continue de travailler. Les paquets, Ollama et \
         Forgejo restent à mettre à jour avec ./installer.sh sur le PC.</p></section>",
    );
    let (class, label) = match progress {
        Progress::Never => ("muted", "aucune mise à jour lancée"),
        Progress::Running => ("wait", "en cours… (la page se recharge seule)"),
        Progress::Done => ("ok", "terminée"),
        Progress::Failed => ("ko", "échouée"),
    };
    let _ = write!(
        b,
        "<h2>Dernière mise à jour</h2><section><p class=\"{class}\">{label}</p>"
    );
    if !log.is_empty() {
        let _ = write!(b, "<pre>{}</pre>", escape(log));
    }
    b.push_str("</section>");
}

fn render_run(line: &str, outcome: Option<bool>, output: &[String]) -> String {
    let (class, label, refresh) = match outcome {
        None => ("wait", "en cours…", Some(3)),
        Some(true) => ("ok", "réussie", None),
        Some(false) => ("ko", "échouée", None),
    };
    let skip = output.len().saturating_sub(SHOWN_LINES);
    let text: Vec<&str> = output[skip..].iter().map(String::as_str).collect();
    let body = format!(
        "{}<main><p><a href=\"/commandes\">← Commandes</a></p><h1>{}</h1>\
         <p class=\"{class}\">Commande {label}</p><pre>{}</pre></main>",
        nav(None, 0),
        escape(line),
        escape(&text.join("\n"))
    );
    page(line, &body, refresh)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use orchestratix_store::NewTicket;
    use tower::ServiceExt;

    /// Dossier vide, propre à chaque test.
    fn temp_dir() -> PathBuf {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("orchestratixd-web-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn state(dir: &std::path::Path) -> AppState {
        let base = dir.join("orchestratix.db");
        Store::open(&base).unwrap();
        // « echo » tient lieu du programme orchestratix : il répète la commande.
        Arc::new(Shared {
            forgejo_http: forgejo_client(),
            forgejo_url: None,
            token: "secret".into(),
            base,
            launcher: Launcher::new("echo".into(), None),
            updater: None,
            sampler: Mutex::new(MachineSampler::new(dir.to_path_buf())),
            runs: Mutex::new(VecDeque::new()),
            next_run: Mutex::new(1),
        })
    }

    fn request(method: &str, uri: &str, cookie: bool, body: &str) -> Request<Body> {
        let mut r = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::HOST, "10.66.0.1:7878");
        if cookie {
            r = r.header(header::COOKIE, "autre=1; orchestratix=secret");
        }
        if method == "POST" {
            r = r.header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        }
        r.body(Body::from(body.to_string())).unwrap()
    }

    async fn text(r: Response) -> String {
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    }

    #[tokio::test]
    async fn the_page_needs_the_token_and_then_a_cookie() {
        let dir = temp_dir();
        let app = router(state(&dir));

        let r = app
            .clone()
            .oneshot(request("GET", "/", false, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

        let r = app
            .clone()
            .oneshot(request("GET", "/entrer?jeton=mauvais", false, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);

        let r = app
            .clone()
            .oneshot(request("GET", "/entrer?jeton=secret", false, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        let cookie = r.headers()[header::SET_COOKIE].to_str().unwrap();
        assert!(cookie.starts_with("orchestratix=secret;"));
        assert!(cookie.contains("SameSite=Lax") && cookie.contains("HttpOnly"));

        // Après le jeton : le choix entre Orchestratix et Forgejo.
        let r = app
            .clone()
            .oneshot(request("GET", "/", true, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let html = text(r).await;
        assert!(html.contains("href=\"/accueil\""));
        assert!(html.contains("href=\"/user/login?redirect_to=%2Fexplore%2Frepos\""));
        let r = app
            .oneshot(request("GET", "/accueil", true, ""))
            .await
            .unwrap();
        assert!(text(r).await.contains("Lancer l'équipe"));
    }

    #[tokio::test]
    async fn the_page_itself_can_send_orders() {
        let dir = temp_dir();
        let app = router(state(&dir));
        let mut r = request("POST", "/commande", true, "ligne=menage");
        r.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("http://10.66.0.1:7878"),
        );
        let r = app.oneshot(r).await.unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
    }

    #[test]
    fn pages_keep_their_origin() {
        // Avec « no-referrer », les navigateurs envoient « Origin: null » et
        // la page refusait ses propres formulaires.
        assert!(page("x", "", None).contains("content=\"same-origin\""));
    }

    #[tokio::test]
    async fn the_token_can_be_typed_on_the_access_page() {
        let dir = temp_dir();
        let app = router(state(&dir));
        let html = text(
            app.clone()
                .oneshot(request("GET", "/", false, ""))
                .await
                .unwrap(),
        )
        .await;
        assert!(html.contains("action=\"/entrer\"") && html.contains("type=\"password\""));
        let r = app
            .clone()
            .oneshot(request("POST", "/entrer", false, "jeton=faux"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let r = app
            .oneshot(request("POST", "/entrer", false, "jeton=+secret+"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert!(
            r.headers()[header::SET_COOKIE]
                .to_str()
                .unwrap()
                .starts_with("orchestratix=secret;")
        );
    }

    #[tokio::test]
    async fn another_site_cannot_send_orders() {
        let dir = temp_dir();
        let app = router(state(&dir));
        let mut r = request("POST", "/commande", true, "ligne=menage");
        r.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://pirate.example"),
        );
        let r = app.oneshot(r).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn questions_link_to_their_forgejo_ticket() {
        let dir = temp_dir();
        let st = state(&dir);
        {
            let mut store = Store::open(&st.base).unwrap();
            let goal = store
                .create_ticket(NewTicket {
                    title: "Un casse-briques <rapide>".into(),
                    goal: true,
                    repository: Some("hugo/cb".into()),
                    ..NewTicket::default()
                })
                .unwrap();
            let q = store
                .ask_questions(
                    goal.id,
                    1,
                    &["Combien de niveaux ?".to_string(), "Souris ?".to_string()],
                )
                .unwrap();
            store.set_question_issue(q[0].id, Some(7)).unwrap();
        }
        let app = router(st.clone());
        let html = text(
            app.clone()
                .oneshot(request("GET", "/accueil", true, ""))
                .await
                .unwrap(),
        )
        .await;
        assert!(html.contains("Combien de niveaux ?"));
        assert!(html.contains("casse-briques &lt;rapide&gt;"));
        assert!(html.contains("href=\"/hugo/cb/issues/7\""));
        assert!(html.contains("prochaine"));
        assert!(!html.contains("/repondre"));
    }

    #[tokio::test]
    async fn architecture_waiting_for_conductor_is_shown_with_its_buttons() {
        let dir = temp_dir();
        let st = state(&dir);
        {
            let mut store = Store::open(&st.base).unwrap();
            let goal = store
                .create_ticket(NewTicket {
                    title: "Un casse-briques".into(),
                    goal: true,
                    ..NewTicket::default()
                })
                .unwrap();
            store
                .propose_dossier(
                    DossierKind::Architecture,
                    goal.id,
                    "hugo/cb",
                    "# Architecture <Jeu>",
                    Some(7),
                )
                .unwrap();
            store
                .set_dossier_status(
                    DossierKind::Architecture,
                    goal.id,
                    orchestratix_store::DossierStatus::AwaitingConductor,
                    None,
                )
                .unwrap();
        }
        let app = router(st.clone());
        let html = text(
            app.clone()
                .oneshot(request("GET", "/accueil", true, ""))
                .await
                .unwrap(),
        )
        .await;
        assert!(html.contains("Architecture à valider"));
        assert!(html.contains("# Architecture &lt;Jeu&gt;"));
        assert!(html.contains("PR n° 7"));
        // L'objectif est désigné par son numéro dans son projet.
        assert!(html.contains("name=\"objectif\" value=\"1\""));
        assert!(html.contains("name=\"projet\" value=\"hugo/cb\""));
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/dossier",
                true,
                "sorte=architecture&objectif=1&projet=hugo%2Fcb&decision=valider",
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
    }

    #[tokio::test]
    async fn the_team_has_its_own_buttons() {
        let dir = temp_dir();
        let app = router(state(&dir));
        let r = app
            .oneshot(request("POST", "/commande", true, "ligne=equipe"))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn new_goals_and_tickets_become_commands() {
        let form = |genre: &str, titre: &str, description: &str| NewForm {
            genre: genre.into(),
            titre: titre.into(),
            description: description.into(),
            jeu: None,
        };
        let words = |l: String| split_words(&l).unwrap();
        assert_eq!(
            words(new_line(&form("objectif", " Un casse-briques ", "3 niveaux"), None).unwrap()),
            ["objectif", "Un casse-briques\n\n3 niveaux"]
        );
        let mut game = form("objectif", "Un casse-briques", "");
        game.jeu = Some("oui".into());
        assert_eq!(
            words(new_line(&game, None).unwrap()),
            ["objectif", "Un casse-briques", "--jeu"]
        );
        assert!(new_line(&form("ticket", "Score", ""), None).is_err());
        assert_eq!(
            words(new_line(&form("ticket", "Score \"x2\"", ""), Some("hugo/cb")).unwrap()),
            [
                "ticket",
                "creer",
                "Score \"x2\"",
                "--depot",
                "hugo/cb",
                "--description",
                ""
            ]
        );
        assert!(new_line(&form("objectif", "  ", ""), None).is_err());
        assert!(new_line(&form("autre", "x", ""), None).is_err());
    }

    #[tokio::test]
    async fn the_update_page_needs_the_sources_folder() {
        let dir = temp_dir();
        let app = router(state(&dir));
        let r = app
            .clone()
            .oneshot(request("POST", "/mise-a-jour", true, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let html = text(
            app.oneshot(request("GET", "/mise-a-jour", true, ""))
                .await
                .unwrap(),
        )
        .await;
        assert!(html.contains("Dossier des sources inconnu"));
    }

    fn board(update: Option<(Progress, String)>) -> Board {
        Board {
            snapshot: Snapshot::default(),
            questions: Vec::new(),
            dossiers: Vec::new(),
            tickets: Vec::new(),
            metrics: Metrics::default(),
            machine: MachineStats::default(),
            repository: None,
            runs: Vec::new(),
            update,
            models: None,
            settings: None,
            projects: None,
        }
    }

    #[test]
    fn a_new_project_numbers_its_tickets_from_one() {
        let mut store = Store::open_in_memory().unwrap();
        for (repo, title) in [
            ("hugo/jeu", "Ancien 1"),
            ("hugo/jeu", "Ancien 2"),
            ("hugo/cb", "Raquette"),
        ] {
            store
                .create_ticket(NewTicket {
                    title: title.into(),
                    repository: Some(repo.into()),
                    ..NewTicket::default()
                })
                .unwrap();
        }
        let mut b = board(None);
        b.repository = Some("hugo/cb".into());
        b.tickets = store
            .tickets()
            .unwrap()
            .into_iter()
            .filter(|t| t.repository == b.repository)
            .collect();
        let html = render_tab(Tab::Tickets, &b);
        assert!(html.contains("<li>n° 1 Raquette"), "{html}");
        assert!(!html.contains("n° 3"));
    }

    #[test]
    fn project_actions_become_command_lines() {
        let words = |l: String| split_words(&l).unwrap();
        let form = |nom: &str, indications: &str, priorite: &str| NewProjectForm {
            nom: nom.into(),
            indications: indications.into(),
            priorite: priorite.into(),
        };
        assert_eq!(
            words(
                new_project_line(&form(" briques ", " Un casse-briques\n3 niveaux ", "haute"))
                    .unwrap()
            ),
            [
                "depot",
                "creer",
                "briques",
                "--priorite",
                "haute",
                "--objectif",
                "Un casse-briques\n3 niveaux"
            ]
        );
        // Sans indications : pas d'objectif, le chef de projet n'a rien à cadrer.
        assert_eq!(
            words(new_project_line(&form("briques", "  ", "")).unwrap()),
            ["depot", "creer", "briques", "--priorite", "normale"]
        );
        assert!(new_project_line(&form("  ", "x", "")).is_err());
        assert!(new_project_line(&form("b", "x", "folle")).is_err());

        let action = |action: &str, nom: &str, confirmer: &str| ProjectForm {
            action: action.into(),
            nom: nom.into(),
            confirmer: confirmer.into(),
        };
        assert_eq!(
            words(project_line(&action("choisir", "hugo/cb", "")).unwrap()),
            ["depot", "choisir", "hugo/cb"]
        );
        assert_eq!(
            words(project_line(&action("archiver", "hugo/cb", "")).unwrap()),
            ["depot", "archiver", "hugo/cb"]
        );
        assert_eq!(
            words(project_line(&action("restaurer", "hugo/cb", "")).unwrap()),
            ["depot", "restaurer", "hugo/cb"]
        );
        assert_eq!(
            words(project_line(&action("supprimer", "hugo/cb", " hugo/cb ")).unwrap()),
            ["depot", "supprimer", "hugo/cb", "--confirmer", "hugo/cb"]
        );
        // Effacer demande le nom retapé à l'identique.
        assert!(project_line(&action("supprimer", "hugo/cb", "hugo/c")).is_err());
        assert!(project_line(&action("supprimer", "hugo/cb", "")).is_err());
        assert!(project_line(&action("choisir", "pas un dépôt", "")).is_err());
        assert!(project_line(&action("autre", "hugo/cb", "")).is_err());
    }

    #[test]
    fn projects_tab_shows_the_current_one_and_what_can_be_done() {
        let project = |name: &str, archived| ProjectView {
            project: orchestratix_forgejo::Project {
                full_name: name.into(),
                description: format!("Description de {name}"),
                archived,
            },
            open: 2,
            done: 5,
        };
        let mut b = board(None);
        b.repository = Some("hugo/cb".into());
        b.projects = Some(Ok(vec![
            project("hugo/cb", false),
            project("hugo/jeu", false),
            project("hugo/pong", true),
        ]));
        let html = render_tab(Tab::Projects, &b);
        // Le projet en cours, partout dans le bandeau et en tête de l'onglet.
        assert!(html.contains("Projet en cours : <a href=\"/projets\">hugo/cb</a>"));
        // Forgejo, servi par la page elle-même.
        assert!(html.contains("href=\"/hugo/cb\""));
        assert!(html.contains("href=\"/hugo/jeu\""));
        assert!(html.contains("Description de hugo/cb") && html.contains("2 ticket(s) ouvert(s)"));
        // Changer de projet : un bouton par autre projet actif.
        assert_eq!(html.matches("value=\"choisir\"").count(), 1);
        assert!(html.contains("name=\"nom\" value=\"hugo/jeu\""));
        // Archivés : restaurer seulement.
        assert!(html.contains("value=\"restaurer\""));
        // Créer : nom, indications et priorité.
        assert!(
            html.contains("action=\"/projets/nouveau\"") && html.contains("name=\"indications\"")
        );
        // Retirer passe par une page de confirmation.
        assert!(html.contains("href=\"/projets/retirer?nom=hugo%2Fjeu\""));

        b.projects = Some(Err("Forgejo ne répond pas".into()));
        let html = render_tab(Tab::Projects, &b);
        assert!(html.contains("Forgejo ne répond pas"));
        b.repository = None;
        assert!(render_tab(Tab::Home, &b).contains("Aucun projet en cours"));
    }

    #[tokio::test]
    async fn removing_a_project_asks_for_confirmation_first() {
        let dir = temp_dir();
        let app = router(state(&dir));
        let html = text(
            app.clone()
                .oneshot(request("GET", "/projets/retirer?nom=hugo%2Fjeu", true, ""))
                .await
                .unwrap(),
        )
        .await;
        assert!(html.contains("value=\"archiver\"") && html.contains("value=\"supprimer\""));
        assert!(html.contains("name=\"confirmer\"") && html.contains("hugo/jeu"));
        // Nom mal retapé : rien n'est lancé.
        let r = app
            .clone()
            .oneshot(request(
                "POST",
                "/projets",
                true,
                "action=supprimer&nom=hugo%2Fjeu&confirmer=hugo",
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::BAD_REQUEST);
        let r = app
            .oneshot(request(
                "POST",
                "/projets",
                true,
                "action=archiver&nom=hugo%2Fjeu",
            ))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
    }

    #[test]
    fn update_log_is_escaped_and_refreshed_while_running() {
        let running = board(Some((Progress::Running, "==> <Compilation>".into())));
        let html = render_tab(Tab::Update, &running);
        assert!(html.contains("&lt;Compilation&gt;"));
        assert!(html.contains("http-equiv=\"refresh\""));
        assert!(!html.contains("action=\"/mise-a-jour\""));
        let done = board(Some((Progress::Done, String::new())));
        let html = render_tab(Tab::Update, &done);
        assert!(!html.contains("http-equiv") && html.contains("Mettre à jour"));
        assert!(render_tab(Tab::Update, &board(None)).contains("Dossier des sources inconnu"));
    }

    #[tokio::test]
    async fn every_tab_opens_and_shows_the_tab_bar() {
        let dir = temp_dir();
        let app = router(state(&dir));
        for tab in Tab::ALL {
            let r = app
                .clone()
                .oneshot(request("GET", tab.path(), true, ""))
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::OK, "{}", tab.path());
            let html = text(r).await;
            assert!(html.contains(&format!("href=\"{}\" class=\"on\"", tab.path())));
            assert!(Tab::ALL.iter().all(|t| html.contains(t.label())));
        }
        let html = text(
            app.oneshot(request("GET", "/metriques", true, ""))
                .await
                .unwrap(),
        )
        .await;
        assert!(html.contains("Objectifs atteints") && html.contains("Échecs de la CI"));
    }

    #[test]
    fn model_choice_becomes_a_command_line() {
        let form = |modele: &str, role: &str, defaut: bool| ModelForm {
            modele: modele.into(),
            role: role.into(),
            defaut: defaut.then(|| "1".into()),
        };
        assert_eq!(
            model_line(&form("gemma4:26b", "", false)).unwrap(),
            "modele choisir \"gemma4:26b\""
        );
        assert_eq!(
            model_line(&form("gpt-oss:20b", "relecteur", false)).unwrap(),
            "modele choisir \"gpt-oss:20b\" --role relecteur"
        );
        assert_eq!(
            model_line(&form("", "qualite", true)).unwrap(),
            "modele choisir --role qualite --defaut"
        );
        assert!(model_line(&form("x", "stagiaire", false)).is_err());
        assert!(model_line(&form(" ", "", false)).is_err());
        let html = render_tab(Tab::Models, &board(None));
        assert!(html.contains("Non lu"));
        let mut b = board(None);
        b.models = Some(ModelsView {
            ollama: Ok((
                "0.40.21".into(),
                vec![InstalledModel {
                    name: "gemma4:26b".into(),
                    size: 18 << 30,
                    parameter_size: "26B".into(),
                    quantization: "Q4_K_M".into(),
                }],
                Vec::new(),
            )),
            roles: vec![
                RoleModel {
                    role: MODEL_ROLES[0],
                    model: "gemma4:26b".into(),
                    own: false,
                },
                RoleModel {
                    role: MODEL_ROLES[1],
                    model: "gpt-oss:20b".into(),
                    own: true,
                },
            ],
            main: "gemma4:26b".into(),
            thinking: 4096,
            context: 16_384,
        });
        let html = render_tab(Tab::Models, &b);
        assert!(html.contains("<option value=\"gemma4:26b\" selected>"));
        assert!(html.contains("non installé") && html.contains("Comme les autres"));
        assert!(html.contains("0.40.21"));
    }

    #[test]
    fn settings_tab_shows_every_key_and_what_changed() {
        let html = render_tab(Tab::Settings, &board(None));
        assert!(html.contains("Non lu"));
        let mut b = board(None);
        let mut settings = Settings::default();
        settings.set("modeles.relecteur", "gpt-oss:20b").unwrap();
        b.settings = Some(Ok(settings));
        let html = render_tab(Tab::Settings, &b);
        assert!(html.contains("<th>modeles.relecteur</th><td>gpt-oss:20b"));
        assert!(html.contains("(défaut : vide)"));
        assert!(html.contains("<th>godot.version</th><td>4.7.2<br>"));
        assert!(html.contains("Modèle du relecteur"));
        b.settings = Some(Err(
            "config.toml : modeles.reflexion : nombre attendu".into()
        ));
        assert!(render_tab(Tab::Settings, &b).contains("nombre attendu"));
    }

    #[tokio::test]
    async fn forgejo_is_served_through_the_page_behind_the_token() {
        use wiremock::matchers::{body_string, header as has_header, method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let forgejo = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/hugo/cb"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<h1>hugo/cb</h1>"))
            .mount(&forgejo)
            .await;
        // Forgejo renvoie vers son ROOT_URL : la page le rend relatif.
        Mock::given(method("GET"))
            .and(path("/user/settings"))
            .respond_with(
                ResponseTemplate::new(303)
                    .insert_header("Location", format!("{}/user/login", forgejo.uri()).as_str())
                    .insert_header("Set-Cookie", "i_like_gitea=abc; Path=/"),
            )
            .mount(&forgejo)
            .await;
        Mock::given(method("POST"))
            .and(path("/user/login"))
            .and(body_string("user_name=hugo"))
            .and(has_header(
                "content-type",
                "application/x-www-form-urlencoded",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_string("connecté"))
            .expect(1)
            .mount(&forgejo)
            .await;
        let dir = temp_dir();
        let mut shared = Arc::into_inner(state(&dir)).unwrap();
        shared.forgejo_url = Some(forgejo.uri());
        let app = router(Arc::new(shared));

        let r = app
            .clone()
            .oneshot(request("GET", "/hugo/cb", true, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(text(r).await, "<h1>hugo/cb</h1>");

        let r = app
            .clone()
            .oneshot(request("GET", "/user/settings", true, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(r.headers()[header::LOCATION], "/user/login");
        assert_eq!(r.headers()[header::SET_COOKIE], "i_like_gitea=abc; Path=/");

        // Sans le jeton de la page, Forgejo n'est pas joignable.
        let r = app
            .clone()
            .oneshot(request("GET", "/hugo/cb", false, ""))
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        // Un autre site ne peut rien envoyer à Forgejo à la place du chef d'orchestre.
        let mut pirate = request("POST", "/user/login", true, "user_name=hugo");
        pirate.headers_mut().insert(
            header::ORIGIN,
            HeaderValue::from_static("https://pirate.example"),
        );
        let r = app.clone().oneshot(pirate).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        let mut pirate = request("POST", "/user/login", true, "user_name=hugo");
        pirate
            .headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static("null"));
        pirate
            .headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        let r = app.clone().oneshot(pirate).await.unwrap();
        assert_eq!(r.status(), StatusCode::FORBIDDEN);
        // Les pages de Forgejo sont en « no-referrer » : origine « null ».
        let mut post = request("POST", "/user/login", true, "user_name=hugo");
        post.headers_mut()
            .insert(header::ORIGIN, HeaderValue::from_static("null"));
        post.headers_mut()
            .insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
        let r = app.oneshot(post).await.unwrap();
        assert_eq!(text(r).await, "connecté");
    }

    #[test]
    fn helpers() {
        assert_eq!(
            escape("<a href=\"x\">&'"),
            "&lt;a href=&quot;x&quot;&gt;&amp;&#39;"
        );
        assert!(same_secret("abc", "abc"));
        assert!(!same_secret("abc", "abd"));
        assert!(!same_secret("abc", "ab"));
        let form = |decision: &str, motif: &str| DossierForm {
            sorte: "architecture".into(),
            objectif: 4,
            projet: "hugo/cb".into(),
            decision: decision.into(),
            motif: motif.into(),
        };
        assert_eq!(
            dossier_line(&form("valider", "")).unwrap(),
            "architecture valider 4 --projet \"hugo/cb\""
        );
        assert_eq!(
            split_words(&dossier_line(&form("refuser", "Trop \"lourd\"")).unwrap()).unwrap(),
            [
                "architecture",
                "refuser",
                "4",
                "--projet",
                "hugo/cb",
                "--motif",
                "Trop \"lourd\""
            ]
        );
        assert!(dossier_line(&form("refuser", "  ")).is_err());
        let mut game = form("refuser", "Trop lent");
        game.sorte = "game-design".into();
        assert_eq!(
            split_words(&dossier_line(&game).unwrap()).unwrap(),
            [
                "game-design",
                "refuser",
                "4",
                "--projet",
                "hugo/cb",
                "--motif",
                "Trop lent"
            ]
        );
        let mut other = form("valider", "");
        other.sorte = "equipe".into();
        assert!(dossier_line(&other).is_err());
    }
}
