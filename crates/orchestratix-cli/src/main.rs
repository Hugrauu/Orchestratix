//! `orchestratix` : la ligne de commande d'Orchestratix.
//!
//! Elle travaille directement sur la base et parle à Ollama et à Forgejo ;
//! la fenêtre et la page web du service de fond passent par elle pour toute
//! action.

mod exigences;

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::OnceLock;

use clap::{Parser, Subcommand, ValueEnum};
use std::collections::{BTreeSet, HashMap, HashSet};

use orchestratix_agents::web::{
    TOOLS_DISABLED_FILE, WebAccess, WebClient, WebTool as Tool, edit_tools_file,
};
use orchestratix_agents::{
    DeveloperConfig, ManagerConfig, Resolution, ReviewerConfig, TestVerdict, TesterConfig, Verdict,
};
use orchestratix_config::Config as Settings;
use orchestratix_core::{
    ChatMessage, ChatRequest, Priority, Role, SkillSet, Team, Ticket, TicketId, TicketStatus,
};
use orchestratix_forgejo::{ForgejoClient, RepoRef, ReviewPosted};
use orchestratix_ollama::OllamaClient;
use orchestratix_scheduler::{GpuQueue, QueueConfig, QueueEvent};
use orchestratix_store::{NewTicket, Store};

/// Pilote l'entreprise d'agents locaux Orchestratix.
#[derive(Debug, Parser)]
#[command(
    name = "orchestratix",
    version = concat!(env!("CARGO_PKG_VERSION"), " (", env!("ORCHESTRATIX_COMMIT"), ")"),
    about
)]
struct Cli {
    /// Adresse du serveur Ollama (par défaut ollama.url de config.toml).
    #[arg(long, global = true)]
    ollama: Option<String>,

    /// Tokens de réflexion accordés au modèle avant chaque réponse
    /// (0 : réponse directe, plus rapide mais moins sûre ; par défaut
    /// modeles.reflexion de config.toml). Ignoré par les modèles qui ne
    /// savent pas réfléchir.
    #[arg(long, global = true)]
    reflexion: Option<u32>,

    /// Fichier de la base de données
    /// (par défaut ~/.local/share/orchestratix/orchestratix.db).
    #[arg(long, global = true, env = "ORCHESTRATIX_DB")]
    base: Option<PathBuf>,

    /// Projet (proprietaire/nom) où chercher les numéros de tickets donnés
    /// en argument ; par défaut le projet en cours. Chaque projet numérote
    /// ses tickets à partir de 1.
    #[arg(long, global = true)]
    projet: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Affiche l'organigramme : postes par équipe.
    Postes {
        /// N'affiche que l'équipe minimale (chef de projet, développeur, relecteur, testeur dev).
        #[arg(long)]
        minimal: bool,
    },
    /// Liste les compétences (skills) de chaque poste : celles de base et
    /// les vôtres, dans ~/.config/orchestratix/skills/.
    Competences {
        /// N'affiche que ce poste (chef-de-projet, developpeur, relecteur…),
        /// ou « tous » avec --activer/--desactiver.
        #[arg(long)]
        poste: Option<String>,
        /// Rallume cette compétence pour le poste (--poste obligatoire).
        #[arg(long, requires = "poste", conflicts_with_all = ["desactiver", "voir"])]
        activer: Option<String>,
        /// Coupe cette compétence pour le poste (--poste obligatoire).
        #[arg(long, requires = "poste", conflicts_with = "voir")]
        desactiver: Option<String>,
        /// Affiche les consignes de cette compétence.
        #[arg(long)]
        voir: Option<String>,
    },
    /// Outils web des postes (recherche_web, lire_page) : lecture seule,
    /// pour se documenter. Sans option : état par poste.
    Outils {
        /// Poste (chef-de-projet, developpeur…) ou « tous ».
        #[arg(long)]
        poste: Option<String>,
        /// Rouvre cet outil pour le poste (--poste obligatoire).
        #[arg(long, requires = "poste", conflicts_with = "desactiver")]
        activer: Option<String>,
        /// Coupe cet outil pour le poste (--poste obligatoire).
        #[arg(long, requires = "poste")]
        desactiver: Option<String>,
        /// Fait une recherche d'essai, comme un agent (vérifie SearXNG).
        #[arg(long, conflicts_with_all = ["activer", "desactiver"])]
        essai: Option<String>,
        /// Adresse du SearXNG local, à la place de celle de config.toml
        /// (« non » : web coupé).
        #[arg(long)]
        recherche_web: Option<String>,
    },
    /// Liste les modèles installés dans Ollama et ceux chargés en mémoire.
    Modeles,
    /// Réglages de ~/.config/orchestratix/config.toml (modèles, adresses,
    /// versions, limites). Sans sous-commande : les valeurs en vigueur.
    Config {
        #[command(subcommand)]
        action: Option<ConfigCommand>,
    },
    /// Pose une question à un modèle, en passant par la file d'attente GPU.
    Demander {
        /// Modèle à utiliser (par exemple qwen3.6:35b-a3b).
        #[arg(short, long)]
        modele: String,
        /// Consignes données au modèle (prompt de rôle).
        #[arg(short, long)]
        systeme: Option<String>,
        /// Température (0 = déterministe).
        #[arg(short, long)]
        temperature: Option<f32>,
        /// Texte de la question.
        question: String,
    },
    /// Gère les tickets.
    #[command(subcommand)]
    Ticket(TicketCommand),
    /// Cahier des charges : exigences (EXG-…) tenues par le chef de projet.
    #[command(subcommand)]
    Exigence(exigences::RequirementCommand),
    /// Dossiers d'architecture : à valider ou refuser par le chef d'orchestre.
    Architecture {
        #[command(subcommand)]
        commande: DossierCommand,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Documents de game design (jeux) : à valider ou refuser par le chef d'orchestre.
    GameDesign {
        #[command(subcommand)]
        commande: DossierCommand,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Plan de vérification : vérifications (TST-…) avec leur méthode I/A/D/T.
    #[command(subcommand)]
    Verification(exigences::VerificationCommand),
    /// Affiche la matrice de conformité d'un dépôt.
    Matrice {
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
    },
    /// Audit du responsable qualité : ce qui empêche encore la recette d'un
    /// dépôt ou d'une version (sans modèle).
    Audit {
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
        /// Version à auditer (par exemple v0.1), sinon tout le dépôt.
        #[arg(long)]
        version: Option<String>,
    },
    /// Recette d'une version : ce qui bloque encore, et les démonstrations à
    /// jouer avant de livrer.
    Recette {
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
        /// Version, par exemple v0.1.
        #[arg(long)]
        version: String,
    },
    /// Valide la recette et livre une version : journal des versions dans
    /// docs/, étiquette git et release dans Forgejo.
    Livrer {
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
        /// Version, par exemple v0.1.
        #[arg(long)]
        version: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Publie le cahier des charges au format OpenSpec (openspec/), le plan de
    /// vérification et la matrice de conformité (docs/) dans le dépôt (un
    /// commit, seulement s'ils ont changé).
    Documents {
        /// Dépôt du projet (proprietaire/nom).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Projets de l'équipe : un projet = un dépôt Forgejo et ses tickets.
    /// L'équipe ne travaille que sur le projet en cours.
    #[command(subcommand, visible_alias = "projet")]
    Depot(DepotCommand),
    /// Choisit le modèle des agents.
    #[command(subcommand)]
    Modele(ModelCommand),
    /// Fait travailler l'agent développeur sur un ticket, jusqu'à la pull request
    /// (ou corrige la PR si le relecteur a demandé des changements).
    Travailler {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Fait relire la pull request d'un ticket par l'agent relecteur.
    Relire {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Testeur (TDD) : écrit les tests GUT du ticket avant le code, ou, si la
    /// PR existe, attend le verdict de la CI.
    Tester {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Fusionne la PR d'un ticket approuvé et testé, et clôt le ticket.
    Integrer {
        /// Numéro du ticket.
        ticket: u64,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Dépose un objectif : le chef de projet le découpe en tickets.
    Objectif {
        /// L'objectif, en une phrase ou un paragraphe.
        texte: String,
        /// Dépôt Forgejo où faire le travail (proprietaire/nom), par défaut
        /// le dépôt courant (`orchestratix depot choisir`).
        #[arg(long, env = "ORCHESTRATIX_DEPOT")]
        depot: String,
        /// Priorité de l'objectif et de ses tickets.
        #[arg(short, long, value_enum, default_value_t = Priorite::Normale)]
        priorite: Priorite,
        /// Découpe directement l'objectif en tâches, sans questions ni
        /// cahier des charges.
        #[arg(long)]
        sans_cadrage: bool,
        /// C'est un jeu : le game designer écrit le document de game design
        /// avant les exigences (automatique pour un dépôt Godot).
        #[arg(long, conflicts_with = "sans_cadrage")]
        jeu: bool,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Liste les questions des agents qui attendent votre réponse. Chacune
    /// est un ticket Forgejo assigné à vous (étiquette « question ») : vous y
    /// répondez en commentaire.
    Questions {
        /// Affiche aussi les questions déjà répondues.
        #[arg(long)]
        toutes: bool,
    },
    /// Fait reprendre un ticket bloqué par le chef de projet (relance ou
    /// redécoupage).
    Debloquer {
        /// Numéro du ticket.
        ticket: u64,
        /// Votre décision sur un ticket qui vous attend : il repart de zéro
        /// depuis la branche principale (sans appel au modèle).
        #[arg(long)]
        relancer: bool,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Fait travailler toute l'équipe sur les tickets ouverts, du plus
    /// prioritaire au moins prioritaire, jusqu'à ce qu'il n'y ait plus rien à
    /// faire sans le chef d'orchestre.
    Equipe {
        /// Nombre maximal de tickets à traiter (sans limite par défaut).
        #[arg(long)]
        limite: Option<usize>,
        /// Dépôts dont importer les tickets Forgejo (en plus de ceux déjà
        /// connus), séparés par des virgules.
        #[arg(long = "depot", env = "ORCHESTRATIX_DEPOT", value_delimiter = ',')]
        depots: Vec<String>,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Affiche les métriques du projet.
    Metriques,
    /// Ordres donnés pendant que l'équipe travaille (une commande d'agent
    /// lancée pendant `equipe` devient un ordre, traité après l'étape en
    /// cours).
    #[command(subcommand)]
    Ordre(OrderCommand),
    /// Montre qui travaille, la file GPU, les tickets et l'état de la
    /// machine (ce que montre l'interface).
    Etat {
        /// Rafraîchit l'affichage toutes les 2 secondes (Ctrl+C pour sortir).
        #[arg(long)]
        suivre: bool,
    },
    /// Synchronise les tickets avec Forgejo : publie ceux d'Orchestratix
    /// (état, journal), importe ceux ouverts à la main, abandonne ceux fermés
    /// à la main.
    Synchroniser {
        /// Dépôts à synchroniser en plus de ceux déjà connus, séparés par des
        /// virgules.
        #[arg(long = "depot", env = "ORCHESTRATIX_DEPOT", value_delimiter = ',')]
        depots: Vec<String>,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Responsable qualité : ferme les pull requests et supprime les branches
    /// des agents qu'aucun ticket en cours ne suit plus, ferme les tickets
    /// Forgejo orphelins ou en double (jamais ce qui a été créé à la main),
    /// puis cherche des failles évidentes sur la branche principale (une
    /// anomalie par alerte ; pas avec --essai).
    Menage {
        /// Montre ce qui serait fait, sans rien changer.
        #[arg(long)]
        essai: bool,
        /// Dépôts à ranger en plus de ceux déjà connus, séparés par des
        /// virgules.
        #[arg(long = "depot", env = "ORCHESTRATIX_DEPOT", value_delimiter = ',')]
        depots: Vec<String>,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Enchaîne développeur, relecteur, testeur et intégrateur jusqu'au ticket
    /// terminé, au blocage ou à l'escalade au chef de projet.
    Cycle {
        /// Numéro du ticket.
        ticket: u64,
        /// S'arrête à la PR prête, sans la fusionner.
        #[arg(long)]
        sans_fusion: bool,
        #[command(flatten)]
        equipe: TeamArgs,
        #[command(flatten)]
        forge: ForgeArgs,
    },
}

#[derive(Debug, Subcommand)]
enum OrderCommand {
    /// Liste les ordres en attente ou en cours.
    Liste {
        /// Affiche aussi les derniers ordres terminés.
        #[arg(long)]
        tous: bool,
    },
    /// Annule un ordre en attente.
    Annuler {
        /// Numéro de l'ordre.
        numero: u64,
    },
}

#[derive(Debug, Subcommand)]
enum ModelCommand {
    /// Liste les modèles installés dans Ollama, un nom par ligne.
    Liste,
    /// Choisit le modèle des agents : il est écrit dans
    /// ~/.config/orchestratix/config.toml (section [modeles]).
    Choisir {
        /// Modèle installé dans Ollama (voir `orchestratix modeles`).
        #[arg(required_unless_present = "defaut")]
        nom: Option<String>,
        /// Rôle seul à changer : developpeur, relecteur, testeur, chef,
        /// architecte, game-designer, responsable-dev, qualite. Sans --role, tous les rôles prennent ce
        /// modèle (les choix faits par rôle sont effacés).
        #[arg(long)]
        role: Option<String>,
        /// Remet le rôle donné par --role sur le modèle dont il hérite.
        #[arg(long, requires = "role", conflicts_with = "nom")]
        defaut: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Change une valeur (exemple : config modifier modeles.reflexion 0).
    Modifier {
        /// Clé, sous la forme section.cle (voir `orchestratix config`).
        cle: String,
        /// Nouvelle valeur (vide : "").
        valeur: String,
    },
    /// Remet la valeur par défaut d'une clé.
    Remettre {
        /// Clé, sous la forme section.cle.
        cle: String,
    },
    /// Crée le fichier s'il n'existe pas, en reprenant les anciens
    /// réglages du fichier env (lancé par installer.sh).
    Creer,
    /// Affiche une seule valeur, brute (pour les scripts).
    Lire {
        /// Clé, sous la forme section.cle.
        cle: String,
    },
}

#[derive(Debug, Subcommand)]
enum DossierCommand {
    /// Liste les dossiers et leur état.
    Liste,
    /// Valide le dossier d'un objectif : sa PR est fusionnée et la suite
    /// de l'objectif peut commencer.
    Valider {
        /// Numéro de l'objectif dans le projet (n° 2 → 2).
        objectif: u64,
    },
    /// Refuse le dossier d'un objectif : sa PR est fermée avec le motif et
    /// son auteur le réécrit.
    Refuser {
        /// Numéro de l'objectif dans le projet (n° 2 → 2).
        objectif: u64,
        /// Ce qui ne va pas, pour l'auteur.
        #[arg(long)]
        motif: String,
    },
}

#[derive(Debug, Subcommand)]
enum DepotCommand {
    /// Propose (par une PR) le workflow de tests Godot/GUT dont le testeur a besoin.
    Preparer {
        /// Dépôt Forgejo (proprietaire/nom).
        depot: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Liste les dépôts Forgejo accessibles avec votre jeton (sans les
    /// archivés, sauf avec --tous).
    Liste {
        /// Montre aussi les projets archivés, et marque le projet en cours.
        #[arg(long)]
        tous: bool,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Choisit le projet en cours, le seul sur lequel travaillent les agents :
    /// il est écrit dans ~/.config/orchestratix/env (ORCHESTRATIX_DEPOT). Une
    /// équipe lancée change de projet à son action suivante.
    Choisir {
        /// Dépôt Forgejo (proprietaire/nom).
        depot: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Crée un dépôt privé prêt pour les agents (projet Godot vide, tests
    /// GUT en CI, comptes des agents), en fait le dépôt courant et, avec
    /// --objectif, y dépose les instructions de départ pour le chef de projet.
    Creer {
        /// Nom du dépôt (lettres, chiffres, - _ .).
        nom: String,
        /// Instructions de départ : un objectif que le chef de projet cadre
        /// (questions, cahier des charges) au prochain tour de l'équipe.
        #[arg(long)]
        objectif: Option<String>,
        /// Priorité de l'objectif.
        #[arg(short, long, value_enum, default_value_t = Priorite::Normale)]
        priorite: Priorite,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Archive un projet : son dépôt Forgejo passe en lecture seule, rien
    /// n'est effacé (« depot restaurer » le rouvre). S'il était le projet en
    /// cours, l'équipe s'arrête de travailler dessus.
    Archiver {
        /// Dépôt Forgejo (proprietaire/nom).
        depot: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Rouvre un projet archivé (sans en faire le projet en cours).
    Restaurer {
        /// Dépôt Forgejo (proprietaire/nom).
        depot: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
    /// Efface un projet pour de bon : le dépôt Forgejo (code, tickets, PR)
    /// et ses tickets en cours dans Orchestratix sont abandonnés.
    /// Irréversible : retapez le nom avec --confirmer.
    Supprimer {
        /// Dépôt Forgejo (proprietaire/nom).
        depot: String,
        /// Le même nom, retapé, pour confirmer.
        #[arg(long)]
        confirmer: String,
        #[command(flatten)]
        forge: ForgeArgs,
    },
}

#[derive(Debug, Subcommand)]
enum TicketCommand {
    /// Crée un ticket.
    Creer {
        /// Titre du ticket.
        titre: String,
        /// Dépôt Forgejo où faire le travail (proprietaire/nom).
        #[arg(long)]
        depot: String,
        /// Description.
        #[arg(short, long, default_value = "")]
        description: String,
        /// Critère d'acceptation (répétable).
        #[arg(short, long = "critere")]
        criteres: Vec<String>,
        /// Priorité.
        #[arg(short, long, value_enum, default_value_t = Priorite::Normale)]
        priorite: Priorite,
        /// Exigences servies par le ticket, séparées par des virgules (EXG-1,EXG-4).
        #[arg(short, long, value_delimiter = ',')]
        exigences: Vec<orchestratix_core::RequirementId>,
        /// Anomalie : traitée avant les nouvelles tâches de même priorité.
        #[arg(long)]
        anomalie: bool,
    },
    /// Liste les tickets.
    Liste,
    /// Affiche un ticket et son journal.
    Voir {
        /// Numéro du ticket.
        ticket: u64,
    },
    /// Abandonne des tickets (ou tous ceux en cours avec --tous). L'agent de
    /// ménage fermera ensuite leurs PR et supprimera leurs branches.
    Abandonner {
        /// Numéros des tickets.
        tickets: Vec<u64>,
        /// Abandonne tous les tickets et objectifs pas encore terminés du
        /// projet (de --projet, sinon le projet en cours).
        #[arg(long)]
        tous: bool,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Priorite {
    Basse,
    Normale,
    Haute,
    Urgente,
}

impl From<Priorite> for Priority {
    fn from(p: Priorite) -> Self {
        match p {
            Priorite::Basse => Priority::Low,
            Priorite::Normale => Priority::Normal,
            Priorite::Haute => Priority::High,
            Priorite::Urgente => Priority::Urgent,
        }
    }
}

#[derive(Debug, clap::Args)]
struct TeamArgs {
    /// Modèle à la place de modeles.defaut de config.toml, pour cette
    /// commande seulement (les modèles choisis par rôle restent).
    #[arg(short, long)]
    modele: Option<String>,
    /// Fenêtre de contexte, en tokens (par défaut modeles.contexte).
    #[arg(long)]
    contexte: Option<u32>,
    /// Adresse du SearXNG local à la place de celle de config.toml
    /// (« non » : web coupé).
    #[arg(long)]
    recherche_web: Option<String>,
}

impl TeamArgs {
    fn web(&self) -> WebAccess {
        web_access(self.recherche_web.as_deref())
    }

    /// Réglages, avec le modèle de --modele.
    fn settings(&self) -> Settings {
        let mut s = settings().clone();
        if let Some(m) = &self.modele {
            s.override_main_model(m);
        }
        s
    }

    fn model(&self, role: &str) -> String {
        self.settings().model(role)
    }

    fn context(&self) -> u32 {
        self.contexte.unwrap_or_else(|| settings().context_tokens())
    }

    fn developer(&self) -> DeveloperConfig {
        DeveloperConfig {
            model: self.model("developpeur"),
            context_tokens: self.context(),
            skills: skill_set(),
            web: self.web(),
            ..Default::default()
        }
    }

    fn tester(&self) -> TesterConfig {
        let s = settings();
        TesterConfig {
            model: self.model("testeur"),
            context_tokens: self.context(),
            skills: skill_set(),
            web: self.web(),
            ci_start_timeout: s.ci_start_timeout(),
            ci_timeout: s.ci_timeout(),
            ..Default::default()
        }
    }

    /// Réglages communs des rôles qui écrivent des documents ou décident.
    fn planner(&self, role: &str) -> ManagerConfig {
        ManagerConfig {
            model: self.model(role),
            context_tokens: self.context(),
            max_framing_questions: settings().framing_questions(),
            skills: skill_set(),
            web: self.web(),
            ..Default::default()
        }
    }

    fn manager(&self) -> ManagerConfig {
        self.planner("chef")
    }

    /// Architecte : de quoi écrire un dossier complet (diagrammes compris).
    fn architect(&self) -> ManagerConfig {
        let mut config = self.planner("architecte");
        config.max_answer_tokens = config.max_answer_tokens.max(8_192);
        config
    }

    /// Game designer : de quoi écrire un document complet.
    fn game_designer(&self) -> ManagerConfig {
        let mut config = self.planner("game-designer");
        config.max_answer_tokens = config.max_answer_tokens.max(8_192);
        config
    }

    fn dev_lead(&self) -> ManagerConfig {
        self.planner("responsable-dev")
    }

    fn quality(&self) -> ManagerConfig {
        self.planner("qualite")
    }

    /// Équipe de test (chef testeur et testeur) : le modèle du testeur.
    fn test_team(&self) -> ManagerConfig {
        self.planner("testeur")
    }

    fn reviewer(&self) -> ReviewerConfig {
        ReviewerConfig {
            model: self.model("relecteur"),
            context_tokens: self.context(),
            skills: skill_set(),
            web: self.web(),
            ..Default::default()
        }
    }
}

#[derive(Debug, clap::Args)]
struct ForgeArgs {
    /// Adresse de Forgejo (par défaut forgejo.url de config.toml).
    #[arg(long)]
    forgejo: Option<String>,
    /// Jeton d'accès Forgejo (Paramètres › Applications).
    #[arg(long, env = "ORCHESTRATIX_FORGEJO_TOKEN", hide_env_values = true)]
    jeton: Option<String>,
    /// Jeton du compte Forgejo du relecteur (par défaut le jeton principal).
    /// Avec un compte à part, le relecteur peut vraiment approuver ou
    /// refuser la PR.
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_RELECTEUR",
        hide_env_values = true
    )]
    jeton_relecteur: Option<String>,
    /// Jeton du compte Forgejo du développeur (par défaut le jeton principal).
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_DEVELOPPEUR",
        hide_env_values = true
    )]
    jeton_developpeur: Option<String>,
    /// Jeton du compte Forgejo du testeur (par défaut le jeton principal).
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_TESTEUR",
        hide_env_values = true
    )]
    jeton_testeur: Option<String>,
    /// Jeton du compte Forgejo de l'intégrateur (par défaut le jeton principal).
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_INTEGRATEUR",
        hide_env_values = true
    )]
    jeton_integrateur: Option<String>,
    /// Jeton du compte Forgejo du chef de projet, qui publie aussi les
    /// tickets (par défaut le jeton principal).
    #[arg(long, env = "ORCHESTRATIX_FORGEJO_TOKEN_CHEF", hide_env_values = true)]
    jeton_chef: Option<String>,
    /// Jeton du compte Forgejo de l'architecte, qui propose le dossier
    /// d'architecture en PR (par défaut le jeton principal).
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_ARCHITECTE",
        hide_env_values = true
    )]
    jeton_architecte: Option<String>,
    /// Jeton du compte Forgejo du game designer, qui propose le document de
    /// game design en PR (par défaut le jeton principal).
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_GAME_DESIGNER",
        hide_env_values = true
    )]
    jeton_game_designer: Option<String>,
    /// Jeton du compte Forgejo du responsable dev (par défaut le jeton
    /// principal).
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_RESPONSABLE_DEV",
        hide_env_values = true
    )]
    jeton_responsable_dev: Option<String>,
    /// Jeton du compte Forgejo de l'agent de ménage (par défaut le jeton
    /// principal).
    #[arg(
        long,
        env = "ORCHESTRATIX_FORGEJO_TOKEN_MENAGE",
        hide_env_values = true
    )]
    jeton_menage: Option<String>,
}

/// Un client Forgejo par agent : chacun signe ses actions de son propre compte.
struct Accounts {
    developer: ForgejoClient,
    reviewer: ForgejoClient,
    tester: ForgejoClient,
    integrator: ForgejoClient,
    manager: ForgejoClient,
    architect: ForgejoClient,
    game_designer: ForgejoClient,
    dev_lead: ForgejoClient,
    janitor: ForgejoClient,
}

impl Accounts {
    /// Compte Forgejo de l'auteur d'un dossier.
    fn dossier_author(&self, role: orchestratix_core::Role) -> &ForgejoClient {
        match role {
            orchestratix_core::Role::Architect => &self.architect,
            orchestratix_core::Role::GameDesigner => &self.game_designer,
            _ => &self.manager,
        }
    }
}

/// Aide affichée quand le jeton Forgejo manque ou est refusé.
const TOKEN_HELP: &str = "\
Pour créer un jeton Forgejo :
  1. Ouvrez Forgejo dans le navigateur, avatar › Paramètres › Applications.
  2. « Générer un nouveau jeton » : un nom (par exemple orchestratix) et les
     permissions « Lecture et écriture » pour repository et pour issue.
  3. Copiez le jeton (il ne sera plus affiché) et ajoutez à ~/.bashrc :
       export ORCHESTRATIX_FORGEJO_TOKEN=le_jeton
  4. Ouvrez un nouveau terminal (ou passez --jeton le_jeton).";

impl ForgeArgs {
    fn token(&self) -> Result<String> {
        match self.jeton.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => Ok(t.to_string()),
            _ => Err(format!(
                "il manque le jeton d'accès Forgejo (ORCHESTRATIX_FORGEJO_TOKEN).\n\n{TOKEN_HELP}"
            )
            .into()),
        }
    }

    fn url(&self) -> String {
        self.forgejo
            .clone()
            .unwrap_or_else(|| settings().forgejo_url())
    }

    fn client(&self) -> Result<ForgejoClient> {
        Ok(ForgejoClient::new(&self.url(), self.token()?))
    }

    /// Client du compte d'un agent, ou du compte principal sans jeton à part.
    fn agent_client(&self, token: &Option<String>) -> Result<ForgejoClient> {
        let token = match token.as_deref().map(str::trim) {
            Some(t) if !t.is_empty() => t.to_string(),
            _ => self.token()?,
        };
        Ok(ForgejoClient::new(&self.url(), token))
    }

    /// Dit quels agents ont leur propre compte Forgejo, et prévient pour
    /// ceux qui retombent sur le compte principal (jeton absent de
    /// l'environnement, souvent un terminal ouvert avant l'installateur).
    fn show_accounts(&self) {
        let agents = [
            ("chef de projet", &self.jeton_chef, "CHEF"),
            ("game designer", &self.jeton_game_designer, "GAME_DESIGNER"),
            ("architecte", &self.jeton_architecte, "ARCHITECTE"),
            (
                "responsable dev",
                &self.jeton_responsable_dev,
                "RESPONSABLE_DEV",
            ),
            ("testeur", &self.jeton_testeur, "TESTEUR"),
            ("développeur", &self.jeton_developpeur, "DEVELOPPEUR"),
            ("relecteur", &self.jeton_relecteur, "RELECTEUR"),
            ("intégrateur", &self.jeton_integrateur, "INTEGRATEUR"),
            ("ménage", &self.jeton_menage, "MENAGE"),
        ];
        let missing: Vec<_> = agents
            .iter()
            .filter(|(_, t, _)| t.as_deref().is_none_or(|t| t.trim().is_empty()))
            .collect();
        if missing.is_empty() {
            println!("Comptes Forgejo : chaque agent agit sous son propre compte.");
            return;
        }
        eprintln!(
            "Attention : {} agissent avec le compte principal, faute de jeton à eux ({}). \
Ouvrez un nouveau terminal après ./installer.sh, ou « source ~/.config/orchestratix/env ».",
            missing
                .iter()
                .map(|(r, _, _)| *r)
                .collect::<Vec<_>>()
                .join(", "),
            missing
                .iter()
                .map(|(_, _, v)| format!("ORCHESTRATIX_FORGEJO_TOKEN_{v}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    fn accounts(&self) -> Result<Accounts> {
        Ok(Accounts {
            developer: self.agent_client(&self.jeton_developpeur)?,
            reviewer: self.agent_client(&self.jeton_relecteur)?,
            tester: self.agent_client(&self.jeton_testeur)?,
            integrator: self.agent_client(&self.jeton_integrateur)?,
            manager: self.agent_client(&self.jeton_chef)?,
            architect: self.agent_client(&self.jeton_architecte)?,
            game_designer: self.agent_client(&self.jeton_game_designer)?,
            dev_lead: self.agent_client(&self.jeton_responsable_dev)?,
            janitor: self.agent_client(&self.jeton_menage)?,
        })
    }
}

/// Budget de réflexion : --reflexion, sinon config.toml.
static THINKING: std::sync::OnceLock<u32> = std::sync::OnceLock::new();

/// Réglages de config.toml, lus au démarrage.
static SETTINGS: std::sync::OnceLock<Settings> = std::sync::OnceLock::new();

/// Réglages lus au démarrage (valeurs par défaut avant).
fn settings() -> &'static Settings {
    SETTINGS.get_or_init(Settings::default)
}

/// Projet choisi par `--projet` pour lire les numéros de tickets.
static PROJECT: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();

/// Le ticket qui porte ce numéro dans le projet de `--projet`, sinon dans
/// le projet en cours : chaque projet numérote ses tickets à partir de 1.
fn ticket_number(store: &Store, number: u64) -> Result<TicketId> {
    let project = chosen_project().ok_or("aucun projet en cours : choisissez-en un (orchestratix projet choisir) ou précisez --projet")?;
    ticket_in(store, &project, number)
}

/// Projet de `--projet`, sinon le projet en cours.
fn chosen_project() -> Option<String> {
    PROJECT.get().cloned().flatten().or_else(current_project)
}

fn ticket_in(store: &Store, project: &str, number: u64) -> Result<TicketId> {
    Ok(store.ticket_by_number(project, number)?)
}

/// Client Ollama avec les réglages de la ligne de commande.
fn ollama_client(url: &str) -> OllamaClient {
    OllamaClient::new(url).with_thinking(
        THINKING
            .get()
            .copied()
            .unwrap_or_else(|| settings().thinking()),
    )
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    // Fichier absent (installation mise à jour) : créé tout de suite avec les
    // réglages de l'ancien fichier env ; `config` s'en occupe lui-même.
    let loaded = if matches!(cli.command, Command::Config { .. }) {
        Settings::load()
    } else {
        Settings::load_or_create(&orchestratix_view::command::load_settings())
    };
    match loaded {
        Ok(s) => {
            let _ = SETTINGS.set(s);
        }
        // `config creer` doit pouvoir tourner quel que soit l'état du fichier.
        Err(e) if !matches!(cli.command, Command::Config { .. }) => {
            eprintln!("erreur : {e}\nCorrigez le fichier, ou voyez « orchestratix config ».");
            return ExitCode::FAILURE;
        }
        Err(_) => {}
    }
    let _ = THINKING.set(cli.reflexion.unwrap_or_else(|| settings().thinking()));
    let _ = PROJECT.set(cli.projet.clone());
    // Journal sur la sortie d'erreur : ce que font les agents et le modèle,
    // pour ne jamais rester devant un écran figé. ORCHESTRATIX_LOG=debug
    // pour plus de détails, =warn pour moins.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env("ORCHESTRATIX_LOG").unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("warn,orchestratix_agents=info,orchestratix_ollama=info,orchestratix_scheduler=info")
            }),
        )
        .with_target(false)
        .with_timer(tracing_subscriber::fmt::time::uptime())
        .with_writer(std::io::stderr)
        .init();
    // Pendant qu'une séance d'équipe tourne, une commande qui fait travailler
    // un agent devient un ordre, traité juste après l'étape en cours (un seul
    // modèle à la fois sur la carte).
    let result = match conductor_order(&cli) {
        Ok(true) => return ExitCode::SUCCESS,
        Ok(false) => dispatch(cli),
        Err(e) => Err(e),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erreur : {e}");
            let text = e.to_string();
            if text.contains("Forgejo a répondu 401") || text.contains("Forgejo a répondu 403") {
                eprintln!(
                    "\nForgejo refuse le jeton : il est faux, expiré, ou n'a pas les bonnes permissions.\n{TOKEN_HELP}"
                );
            }
            ExitCode::FAILURE
        }
    }
}

/// Séance d'`orchestratix equipe` en cours, d'après la base.
fn team_running(store: &Store) -> Result<bool> {
    Ok(store
        .team_status()?
        .pid
        .is_some_and(orchestratix_view::machine::process_alive))
}

/// Si une séance d'équipe tourne et que la commande fait travailler un
/// agent, l'enregistre comme ordre et renvoie vrai.
fn conductor_order(cli: &Cli) -> Result<bool> {
    use orchestratix_store::OrderKind;
    let (kind, ticket, depots): (OrderKind, Option<u64>, &[String]) = match &cli.command {
        Command::Travailler { ticket, .. } => (OrderKind::Develop, Some(*ticket), &[]),
        Command::Relire { ticket, .. } => (OrderKind::Review, Some(*ticket), &[]),
        Command::Tester { ticket, .. } => (OrderKind::Test, Some(*ticket), &[]),
        Command::Integrer { ticket, .. } => (OrderKind::Integrate, Some(*ticket), &[]),
        Command::Cycle { ticket, .. } => (OrderKind::Advance, Some(*ticket), &[]),
        Command::Debloquer {
            ticket,
            relancer: false,
            ..
        } => (OrderKind::Unblock, Some(*ticket), &[]),
        Command::Menage {
            essai: false,
            depots,
            ..
        } => (OrderKind::Tidy, None, depots.as_slice()),
        Command::Objectif { .. } | Command::Equipe { .. } => (OrderKind::Advance, None, &[]),
        _ => return Ok(false),
    };
    let mut store = open_store(cli.base.clone())?;
    if !team_running(&store)? {
        return Ok(false);
    }
    let label = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    match &cli.command {
        Command::Equipe { .. } => {
            return Err("l'équipe travaille déjà (orchestratix etat pour la suivre)".into());
        }
        Command::Objectif {
            texte,
            depot,
            priorite,
            sans_cadrage,
            jeu,
            ..
        } => {
            if RepoRef::parse(depot).is_none() {
                return Err(
                    format!("dépôt « {depot} » invalide : attendu proprietaire/nom").into(),
                );
            }
            let id = orchestratix_agents::manager::create_goal(
                &mut store,
                texte,
                depot,
                (*priorite).into(),
            )?;
            if !sans_cadrage {
                store.set_framing(id, orchestratix_store::Framing::Interview)?;
            }
            store.set_game(id, *jeu)?;
            let o = store.create_order(kind, Some(id), None, &label)?;
            println!(
                "Objectif {} enregistré. L'équipe travaille : ordre {} en attente, le chef de projet s'en occupe juste après l'étape en cours.",
                store.reference(id),
                o.id
            );
        }
        Command::Menage { .. } => {
            let repos = known_repositories(&store, depots).unwrap_or_default();
            if repos.is_empty() {
                return Err("aucun dépôt connu : précisez --depot".into());
            }
            for repo in repos {
                let o = store.create_order(kind, None, Some(&repo), &label)?;
                println!(
                    "L'équipe travaille : ordre {} (ménage de {repo}) en attente, traité juste après l'étape en cours.",
                    o.id
                );
            }
        }
        _ => {
            let id = ticket_number(&store, ticket.expect("commande sur un ticket"))?;
            let o = store.create_order(kind, Some(id), None, &label)?;
            println!(
                "L'équipe travaille : ordre {} en attente, traité juste après l'étape en cours (orchestratix ordre liste).",
                o.id
            );
        }
    }
    Ok(true)
}

fn dispatch(cli: Cli) -> Result {
    let ollama = cli.ollama.unwrap_or_else(|| settings().ollama_url());
    match cli.command {
        Command::Postes { minimal } => {
            postes(minimal);
            Ok(())
        }
        Command::Competences {
            poste,
            activer,
            desactiver,
            voir,
        } => match (activer, desactiver, voir) {
            (Some(name), _, _) => toggle_skill(poste.as_deref().unwrap_or("tous"), &name, false),
            (_, Some(name), _) => toggle_skill(poste.as_deref().unwrap_or("tous"), &name, true),
            (_, _, Some(name)) => show_skill(&name),
            _ => competences(poste.as_deref()),
        },
        Command::Outils {
            poste,
            activer,
            desactiver,
            essai,
            recherche_web,
        } => match (activer, desactiver, essai) {
            (Some(tool), _, _) => toggle_tool(poste.as_deref().unwrap_or("tous"), &tool, false),
            (_, Some(tool), _) => toggle_tool(poste.as_deref().unwrap_or("tous"), &tool, true),
            (_, _, Some(query)) => runtime().block_on(try_search(recherche_web.as_deref(), &query)),
            _ => outils(recherche_web.as_deref(), poste.as_deref()),
        },
        Command::Modeles => runtime().block_on(modeles(&ollama)),
        Command::Config { action } => config_command(action),
        Command::Demander {
            modele,
            systeme,
            temperature,
            question,
        } => {
            let mut messages = Vec::new();
            if let Some(s) = systeme {
                messages.push(ChatMessage::system(s));
            }
            messages.push(ChatMessage::user(question));
            let mut request = ChatRequest::new(modele, messages);
            request.temperature = temperature;
            runtime().block_on(demander(&ollama, request))
        }
        Command::Ticket(cmd) => open_store(cli.base).and_then(|mut store| ticket(&mut store, cmd)),
        Command::Exigence(cmd) => {
            open_store(cli.base).and_then(|mut store| exigences::requirement(&mut store, cmd))
        }
        Command::Verification(cmd) => {
            open_store(cli.base).and_then(|mut store| exigences::verification(&mut store, cmd))
        }
        Command::Architecture { commande, forge } => open_store(cli.base).and_then(|mut store| {
            runtime().block_on(dossier(
                &forge,
                &mut store,
                &orchestratix_agents::architect::SPEC,
                commande,
            ))
        }),
        Command::GameDesign { commande, forge } => open_store(cli.base).and_then(|mut store| {
            runtime().block_on(dossier(
                &forge,
                &mut store,
                &orchestratix_agents::game_designer::SPEC,
                commande,
            ))
        }),
        Command::Questions { toutes } => {
            open_store(cli.base).and_then(|store| questions(&store, toutes))
        }
        Command::Matrice { depot } => {
            open_store(cli.base).and_then(|store| exigences::matrix(&store, &depot))
        }
        Command::Documents { depot, forge } => open_store(cli.base)
            .and_then(|store| runtime().block_on(publish_documents(&store, &depot, &forge))),
        Command::Travailler {
            ticket,
            equipe,
            forge,
        } => agents(
            cli.base,
            &ollama,
            &forge,
            &equipe,
            ticket,
            Mode::Develop,
        ),
        Command::Relire {
            ticket,
            equipe,
            forge,
        } => agents(cli.base, &ollama, &forge, &equipe, ticket, Mode::Review),
        Command::Tester {
            ticket,
            equipe,
            forge,
        } => agents(cli.base, &ollama, &forge, &equipe, ticket, Mode::Test),
        Command::Cycle {
            ticket,
            sans_fusion,
            equipe,
            forge,
        } => agents(
            cli.base,
            &ollama,
            &forge,
            &equipe,
            ticket,
            Mode::Cycle {
                merge: !sans_fusion,
            },
        ),
        Command::Objectif {
            texte,
            depot,
            priorite,
            sans_cadrage,
            jeu,
            equipe,
            forge,
        } => {
            if RepoRef::parse(&depot).is_none() {
                Err(format!("dépôt « {depot} » invalide : attendu proprietaire/nom").into())
            } else {
                // Vérifié avant d'enregistrer l'objectif, pour ne pas le
                // laisser orphelin.
                forge
                    .token()
                    .and_then(|_| db_path(cli.base.clone()))
                    .and_then(|path| {
                        let mut store = open_store(Some(path.clone()))?;
                        let id = orchestratix_agents::manager::create_goal(
                            &mut store,
                            &texte,
                            &depot,
                            priorite.into(),
                        )?;
                        store.set_game(id, jeu)?;
                        println!("Objectif {} enregistré.", store.reference(id));
                        let mode = if sans_cadrage {
                            Mode::Plan
                        } else {
                            store.set_framing(id, orchestratix_store::Framing::Interview)?;
                            Mode::Frame
                        };
                        runtime().block_on(run_agents(
                            &ollama,
                            &forge,
                            &equipe,
                            &mut store,
                            id,
                            mode,
                            gpu_observer(&path)?,
                        ))
                    })
            }
        }
        Command::Debloquer {
            ticket,
            relancer: true,
            forge,
            ..
        } => open_store(cli.base).and_then(|mut store| {
            let client = forge.accounts()?.manager;
            runtime().block_on(async {
                let id = ticket_number(&store, ticket)?;
                orchestratix_agents::manager::relaunch_by_conductor(&client, &mut store, id).await?;
                println!("Ticket n° {ticket} relancé depuis la branche principale.");
                Ok(())
            })
        }),
        Command::Debloquer {
            ticket,
            equipe,
            forge,
            ..
        } => agents(
            cli.base,
            &ollama,
            &forge,
            &equipe,
            ticket,
            Mode::Unblock,
        ),
        Command::Equipe {
            limite,
            depots,
            equipe,
            forge,
        } => agents(
            cli.base,
            &ollama,
            &forge,
            &equipe,
            0,
            Mode::Team {
                limit: limite,
                depots,
            },
        ),
        Command::Synchroniser { depots, forge } => open_store(cli.base).and_then(|mut store| {
            let client = forge.accounts()?.manager;
            runtime().block_on(async {
                if !synchronize(&client, &mut store, &depots, true).await {
                    return Err("synchronisation incomplète".into());
                }
                Ok(())
            })
        }),
        Command::Menage {
            essai,
            depots,
            forge,
        } => open_store(cli.base).and_then(|mut store| {
            let client = forge.accounts()?.janitor;
            runtime().block_on(async {
                let mut ok = tidy(&client, &store, &depots, essai, true).await;
                if !essai {
                    ok &= security(&client, &mut store, &depots).await;
                }
                if !ok {
                    return Err("ménage incomplet".into());
                }
                Ok(())
            })
        }),
        Command::Audit { depot, version } => open_store(cli.base)
            .and_then(|store| exigences::audit(&store, &depot, version.as_deref())),
        Command::Recette { depot, version } => {
            open_store(cli.base).and_then(|store| exigences::acceptance(&store, &depot, &version))
        }
        Command::Livrer {
            depot,
            version,
            forge,
        } => open_store(cli.base).and_then(|mut store| {
            let client = forge.accounts()?.integrator;
            runtime().block_on(async {
                let r = orchestratix_agents::release::release(&client, &mut store, &depot, &version)
                    .await?;
                println!(
                    "Responsable release : version {version} livrée (commit {}).\n  {}\nJournal des versions : {}",
                    &r.commit[..r.commit.len().min(8)],
                    r.url,
                    orchestratix_agents::release::CHANGELOG_PATH
                );
                Ok(())
            })
        }),
        Command::Metriques => open_store(cli.base).and_then(|store| metriques(&store)),
        Command::Ordre(cmd) => open_store(cli.base).and_then(|mut store| ordre(&mut store, cmd)),
        Command::Etat { suivre } => db_path(cli.base).and_then(|path| etat(&path, suivre)),
        Command::Integrer { ticket, forge } => open_store(cli.base).and_then(|mut store| {
            let client = forge.accounts()?.integrator;
            let id = ticket_number(&store, ticket)?;
            runtime()
                .block_on(integrate(&client, &mut store, id))
                .map(|_| ())
        }),
        Command::Depot(DepotCommand::Preparer { depot, forge }) => {
            runtime().block_on(preparer(&depot, &forge))
        }
        Command::Depot(DepotCommand::Liste { tous: false, forge }) => runtime().block_on(async {
            for name in forge.client()?.user_repositories().await? {
                println!("{name}");
            }
            Ok(())
        }),
        Command::Depot(DepotCommand::Liste { tous: true, forge }) => runtime().block_on(async {
            let projects = forge.client()?.projects().await?;
            print!("{}", project_list(&projects, current_project().as_deref()));
            Ok(())
        }),
        Command::Depot(DepotCommand::Archiver { depot, forge }) => {
            runtime().block_on(archive_project(&depot, true, &forge))
        }
        Command::Depot(DepotCommand::Restaurer { depot, forge }) => {
            runtime().block_on(archive_project(&depot, false, &forge))
        }
        Command::Depot(DepotCommand::Supprimer {
            depot,
            confirmer,
            forge,
        }) => runtime().block_on(delete_project(cli.base.clone(), &depot, &confirmer, &forge)),
        Command::Modele(ModelCommand::Liste) => runtime().block_on(async {
            for m in OllamaClient::new(&ollama).installed_models().await? {
                println!("{}", m.name);
            }
            Ok(())
        }),
        Command::Modele(ModelCommand::Choisir { nom, role, defaut }) => {
            runtime().block_on(choose_model(
                &ollama,
                nom.as_deref().unwrap_or_default(),
                role.as_deref(),
                defaut,
            ))
        }
        Command::Depot(DepotCommand::Choisir { depot, forge }) => {
            runtime().block_on(choose_repository(&depot, &forge))
        }
        Command::Depot(DepotCommand::Creer {
            nom,
            objectif,
            priorite,
            forge,
        }) => runtime().block_on(create_repository(
            cli.base.clone(),
            &nom,
            objectif.as_deref(),
            priorite.into(),
            &forge,
        )),
    }
}

type Result<T = ()> = std::result::Result<T, Box<dyn std::error::Error>>;

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("création du runtime tokio")
}

fn postes(minimal: bool) {
    println!(
        "Chef d'orchestre : vous (répondez aux questions, validez le cahier des charges et la recette)"
    );
    for team in Team::ALL {
        let roles: Vec<Role> = Role::ALL
            .into_iter()
            .filter(|r| r.team() == team && (!minimal || Role::MINIMAL_TEAM.contains(r)))
            .collect();
        if roles.is_empty() {
            continue;
        }
        println!("\n{team}");
        for role in roles {
            let veto = if role.can_reject_deliverable() {
                "peut refuser un livrable"
            } else {
                "ne refuse pas de livrable"
            };
            println!("  {:<20} {} ({veto})", role.title(), role.summary());
        }
    }
}

/// Adresse du SearXNG des agents : celle de --recherche-web (« non » :
/// coupée), sinon celle de config.toml si la recherche y est active.
fn search_url(flag: Option<&str>) -> Option<String> {
    let url = match flag {
        Some(f) => f.trim().to_string(),
        None => settings().web_search_url()?,
    };
    (!url.is_empty() && !url.eq_ignore_ascii_case("non")).then_some(url)
}

/// Recherche web des agents (voir [`search_url`]), ou rien.
fn web_access(flag: Option<&str>) -> WebAccess {
    let Some(url) = search_url(flag) else {
        return WebAccess::default();
    };
    let file = settings_file()
        .ok()
        .map(|f| f.with_file_name(TOOLS_DISABLED_FILE));
    WebAccess::new(WebClient::new(url), file)
}

fn role_or_all(poste: &str) -> std::result::Result<Option<Role>, String> {
    match poste {
        "tous" => Ok(None),
        key => Role::from_key(key).map(Some).ok_or_else(|| {
            let known: Vec<&str> = Role::ALL.iter().map(|r| r.key()).collect();
            format!(
                "poste inconnu « {key} » (postes : tous, {})",
                known.join(", ")
            )
        }),
    }
}

/// État des outils web par poste.
fn outils(url: Option<&str>, poste: Option<&str>) -> Result {
    let web = web_access(url);
    let roles = match poste.map(role_or_all).transpose()? {
        Some(Some(role)) => vec![role],
        _ => Role::ALL.to_vec(),
    };
    if !web.is_configured() {
        println!(
            "Recherche web coupée : recherche_web.active vaut non dans config.toml (installer.sh l'active quand SearXNG répond)."
        );
        return Ok(());
    }
    println!(
        "Recherche web en lecture seule par {} :",
        search_url(url).unwrap_or_default()
    );
    for role in roles {
        let tools: Vec<&str> = web.tools_for(role).iter().map(|t| t.name()).collect();
        let tools = if tools.is_empty() {
            "aucun".to_string()
        } else {
            tools.join(", ")
        };
        println!(
            "  {:<40} {tools}",
            format!("{} ({})", role.title(), role.key())
        );
    }
    if let Ok(file) = settings_file() {
        println!(
            "\nOutils coupés : {} (« orchestratix outils --poste P --desactiver OUTIL »).",
            file.with_file_name(TOOLS_DISABLED_FILE).display()
        );
    }
    Ok(())
}

/// Coupe ou rouvre un outil web pour un poste (« tous » : tous les postes).
fn toggle_tool(poste: &str, name: &str, disable: bool) -> Result {
    let role = role_or_all(poste)?;
    let tool = Tool::from_name(name).ok_or_else(|| {
        let known: Vec<&str> = Tool::ALL.iter().map(|t| t.name()).collect();
        format!("outil inconnu « {name} » (outils : {})", known.join(", "))
    })?;
    let file = settings_file()?.with_file_name(TOOLS_DISABLED_FILE);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    std::fs::write(&file, edit_tools_file(&text, role, tool, disable))?;
    let who = role.map_or("tous les postes".to_string(), |r| r.title().to_string());
    let what = if disable { "coupé" } else { "rouvert" };
    println!(
        "Outil {name} {what} pour {who}. Pris en compte au prochain appel d'un agent, même si l'équipe travaille déjà."
    );
    Ok(())
}

/// Recherche d'essai, pour vérifier SearXNG.
async fn try_search(flag: Option<&str>, query: &str) -> Result {
    let url = search_url(flag)
        .ok_or("recherche web coupée : recherche_web.active vaut non dans config.toml")?;
    let call = orchestratix_core::ToolCall {
        name: Tool::Search.name().into(),
        arguments: serde_json::json!({ "requete": query }).to_string(),
    };
    let outcome = WebClient::new(&url).run(&call).await;
    println!("{}\n\n{}", outcome.note, outcome.for_model);
    Ok(())
}

/// Dossier des compétences personnelles du chef d'orchestre.
fn skills_dir() -> Result<PathBuf> {
    Ok(settings_file()?.with_file_name("skills"))
}

/// Compétences de l'équipe : celles de base, remplacées ou complétées par
/// les fichiers du dossier personnel. Lues une fois par commande.
fn skill_set() -> SkillSet {
    static SKILLS: OnceLock<SkillSet> = OnceLock::new();
    SKILLS
        .get_or_init(|| {
            let Ok(dir) = skills_dir() else {
                return SkillSet::builtin();
            };
            // Le dossier est relu à chaque appel d'un agent : une équipe
            // lancée suit les compétences coupées ou modifiées entre-temps.
            let (set, problems) = SkillSet::with_user_dir(&dir);
            for problem in problems {
                eprintln!("Compétence ignorée : {problem}");
            }
            set
        })
        .clone()
}

fn competences(poste: Option<&str>) -> Result {
    let roles: Vec<Role> = match poste {
        Some(key) => vec![Role::from_key(key).ok_or_else(|| {
            let known: Vec<&str> = Role::ALL.iter().map(|r| r.key()).collect();
            format!("poste inconnu « {key} » (postes : {})", known.join(", "))
        })?],
        None => Role::ALL.to_vec(),
    };
    let set = skill_set();
    print!("{}", skills_report(&set, &roles));
    if let Ok(dir) = skills_dir() {
        println!(
            "\nVos compétences : {} (un fichier .md par compétence ; même nom = remplace celle de base, « actif: non » la coupe).",
            dir.display()
        );
    }
    Ok(())
}

/// Coupe ou rallume une compétence pour un poste (« tous » : tous les
/// postes), dans le fichier des compétences coupées.
fn toggle_skill(poste: &str, name: &str, disable: bool) -> Result {
    let role = match poste {
        "tous" => None,
        key => Some(Role::from_key(key).ok_or_else(|| {
            let known: Vec<&str> = Role::ALL.iter().map(|r| r.key()).collect();
            format!(
                "poste inconnu « {key} » (postes : tous, {})",
                known.join(", ")
            )
        })?),
    };
    let set = skill_set();
    let skill = set
        .all()
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("compétence inconnue « {name} » (orchestratix competences)"))?;
    if let Some(role) = role
        && !(skill.roles.is_empty() || skill.roles.contains(&role))
    {
        return Err(format!("la compétence « {name} » ne sert pas au poste {role}").into());
    }
    let dir = skills_dir()?;
    std::fs::create_dir_all(&dir)?;
    let file = dir.join(orchestratix_core::DISABLED_FILE);
    let text = match std::fs::read_to_string(&file) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    std::fs::write(
        &file,
        orchestratix_core::edit_disabled(&text, role, name, disable),
    )?;
    let who = role.map_or("tous les postes".to_string(), |r| r.title().to_string());
    let what = if disable { "coupée" } else { "rallumée" };
    println!(
        "Compétence {name} {what} pour {who}. Prise en compte au prochain appel d'un agent, même si l'équipe travaille déjà."
    );
    Ok(())
}

fn show_skill(name: &str) -> Result {
    let set = skill_set();
    let skill = set
        .all()
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| format!("compétence inconnue « {name} » (orchestratix competences)"))?;
    println!(
        "{} ({}) : {}\n\n{}",
        skill.name, skill.origin, skill.description, skill.body
    );
    Ok(())
}

/// Compétences de chaque poste, avec leurs conditions.
fn skills_report(set: &SkillSet, roles: &[Role]) -> String {
    let mut out = String::new();
    for &role in roles {
        out.push_str(&format!("{} ({})\n", role.title(), role.key()));
        let mut any = false;
        for s in set.for_role(role) {
            any = true;
            let mut when = Vec::new();
            if let Some(p) = &s.project {
                when.push(format!("projet {p}"));
            }
            if !s.steps.is_empty() {
                when.push(format!("étapes : {}", s.steps.join(", ")));
            }
            if !s.keywords.is_empty() {
                when.push(format!("mots : {}", s.keywords.join(", ")));
            }
            let when = if when.is_empty() {
                "toujours".to_string()
            } else {
                when.join(" ; ")
            };
            let state = if set.is_active(role, s) {
                ""
            } else {
                " [coupée]"
            };
            out.push_str(&format!(
                "  {:<22} {} ({}, {when}){state}\n",
                s.name, s.description, s.origin
            ));
        }
        if !any {
            out.push_str("  (aucune)\n");
        }
    }
    out
}

async fn modeles(url: &str) -> Result {
    let client = OllamaClient::new(url);
    let (installed, loaded) = tokio::try_join!(client.installed_models(), client.loaded_models())?;
    if installed.is_empty() {
        println!(
            "Aucun modèle installé. Exemple : ollama pull {}",
            settings().model("developpeur")
        );
    }
    for m in &installed {
        let state = match loaded.iter().find(|l| l.name == m.name) {
            // Un mélange d'experts trop gros pour la carte garde ses experts
            // en mémoire vive : c'est voulu, on l'affiche.
            Some(l) if l.size_vram < l.size => format!(
                "chargé, {} en VRAM et {} en mémoire vive",
                gib(l.size_vram),
                gib(l.size - l.size_vram)
            ),
            Some(l) => format!("chargé, {} en VRAM", gib(l.size_vram)),
            None => String::new(),
        };
        println!(
            "{:<32} {:>8} {:>6} {:<8} {state}",
            m.name,
            gib(m.size),
            m.parameter_size,
            m.quantization
        );
    }
    print_model_settings(&installed);
    Ok(())
}

/// Projet en cours, relu à chaque appel : celui du fichier des réglages
/// (écrit par `depot choisir`), sinon celui de l'environnement. Une équipe
/// lancée change ainsi de projet sans redémarrer.
fn current_project() -> Option<String> {
    use orchestratix_view::command::{Launcher, load_settings};
    Launcher::new("orchestratix".into(), None)
        .with_settings(load_settings())
        .current_repository()
}

/// Modèle de chaque rôle au prochain lancement de l'équipe, réflexion.
fn print_model_settings(installed: &[orchestratix_ollama::InstalledModel]) {
    let config = settings();
    println!("\nModèle par rôle (au prochain lancement de l'équipe) :");
    for orchestratix_config::RoleModel { role, model, own } in config.role_models() {
        let label = role.label;
        let mut notes = Vec::new();
        if own {
            notes.push("choisi pour ce rôle");
        }
        if !installed.is_empty() && !installed.iter().any(|m| m.name == model) {
            notes.push("NON INSTALLÉ");
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join(", "))
        };
        println!("  {label:<26} {model}{notes}");
    }
    println!(
        "Réflexion : {} tokens (modèles qui savent réfléchir) ; contexte : {} tokens",
        config.thinking(),
        config.context_tokens()
    );
    println!(
        "Changer : orchestratix modele choisir NOM [--role ROLE] ; tout : orchestratix config"
    );
}

async fn demander(url: &str, request: ChatRequest) -> Result {
    let (queue, worker) = GpuQueue::new(ollama_client(url), QueueConfig::default());
    let answer = queue.submit(request, Priority::Normal);
    drop(queue);
    let (answer, ()) = tokio::join!(answer, worker.run());
    let answer = answer?;
    println!("{}", answer.message.content);
    let secs = answer.duration.as_secs_f64();
    let speed = if secs > 0.0 {
        f64::from(answer.completion_tokens) / secs
    } else {
        0.0
    };
    eprintln!(
        "\n[{} tokens lus, {} générés, {secs:.1} s, {speed:.1} tokens/s chargement compris]",
        answer.prompt_tokens, answer.completion_tokens
    );
    Ok(())
}

fn open_store(path: Option<PathBuf>) -> Result<Store> {
    let path = db_path(path)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    Ok(Store::open(&path)?)
}

/// Emplacement de la base : `--base`, sinon ~/.local/share/orchestratix.
fn db_path(path: Option<PathBuf>) -> Result<PathBuf> {
    match path {
        Some(p) => Ok(p),
        None => orchestratix_store::default_path()
            .ok_or_else(|| "impossible de trouver le dossier personnel : utilisez --base".into()),
    }
}

fn ordre(store: &mut Store, cmd: OrderCommand) -> Result {
    match cmd {
        OrderCommand::Liste { tous } => {
            let orders = store.orders(tous)?;
            if orders.is_empty() {
                println!("Aucun ordre en attente.");
            }
            for o in orders {
                let note = if o.note.is_empty() {
                    String::new()
                } else {
                    format!(" — {}", o.note)
                };
                println!("{:>4}  {:<11} {}{note}", o.id, o.status.label(), o.label);
            }
            if !team_running(store)? && !store.orders(false)?.is_empty() {
                println!(
                    "\nL'équipe ne travaille pas : orchestratix equipe traitera ces ordres en premier."
                );
            }
        }
        OrderCommand::Annuler { numero } => {
            let o = store.cancel_order(numero)?;
            println!("Ordre {} annulé ({}).", o.id, o.label);
        }
    }
    Ok(())
}

/// Affiche l'état de l'équipe et de la machine, une fois ou en continu.
fn etat(path: &std::path::Path, follow: bool) -> Result {
    use orchestratix_view::{MachineSampler, Snapshot};
    let store = Store::open(path)?;
    let mut sampler = MachineSampler::new(path.parent().unwrap_or(path));
    // La charge du processeur se mesure entre deux relevés.
    sampler.sample();
    std::thread::sleep(std::time::Duration::from_millis(300));
    loop {
        let snap = Snapshot::load(&store, current_project().as_deref())?;
        let machine = sampler.sample();
        if follow {
            // Efface l'écran du terminal.
            print!("\x1b[2J\x1b[H");
        }
        print!("{}", render_state(&snap, &machine));
        if !follow {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_secs(2));
    }
}

fn render_state(snap: &orchestratix_view::Snapshot, m: &orchestratix_view::MachineStats) -> String {
    use orchestratix_view::machine::megabytes;
    use std::fmt::Write;
    let mut o = String::new();
    let _ = writeln!(
        o,
        "Projet en cours : {}",
        snap.project
            .as_deref()
            .unwrap_or("aucun (orchestratix depot choisir proprietaire/nom)")
    );
    let t = &snap.team;
    match (&t.running, &t.since) {
        (true, since) => {
            let _ = writeln!(
                o,
                "Équipe : au travail depuis {}",
                since.as_deref().unwrap_or("?")
            );
        }
        (false, _) => {
            let _ = writeln!(o, "Équipe : arrêtée (orchestratix equipe pour la lancer)");
        }
    }
    let gpu = if t.gpu_busy { "génère" } else { "libre" };
    let model = t.model.as_deref().unwrap_or("aucun modèle utilisé");
    let speed = t
        .tokens_per_second
        .map(|s| format!(", {s:.0} tokens/s au dernier appel"))
        .unwrap_or_default();
    let _ = writeln!(
        o,
        "File GPU : {gpu}, {} en attente ; {model}{speed}",
        t.gpu_waiting
    );
    let line = format!("Machine : {}", m.summary());
    let _ = writeln!(o, "{line}");
    let kwh = orchestratix_view::machine::energy_label;
    let mut energy = match &m.power {
        Some(p) => format!("Électricité : {}", p.summary()),
        None => "Électricité : ?".into(),
    };
    if let Some(wh) = t.energy_wh {
        let _ = write!(energy, " ; séance {}", kwh(wh));
    }
    if let Some(wh) = t.total_energy_wh {
        let _ = write!(energy, " ; total {}", kwh(wh));
    }
    let _ = writeln!(o, "{energy}\n\nAgents :");
    for a in &snap.agents {
        let what = a.state.summary();
        let _ = writeln!(o, "  {:<20} {what}", a.role.title());
    }
    let c = &snap.tickets;
    let _ = writeln!(
        o,
        "\nTickets : {} à faire · {} en cours · {} bloqués · {} terminés",
        c.todo, c.in_progress, c.blocked, c.done
    );
    if snap.requirements.total > 0 {
        let _ = writeln!(
            o,
            "Exigences conformes : {} / {}",
            snap.requirements.compliant, snap.requirements.total
        );
    }
    if !snap.ci.is_empty() {
        let _ = writeln!(o, "\nCI :");
        for r in &snap.ci {
            let detail = if r.detail.is_empty() {
                String::new()
            } else {
                format!(" ({})", r.detail)
            };
            let _ = writeln!(
                o,
                "  {:<9} {}{detail}  [{} {}]",
                r.state.label(),
                orchestratix_view::ci_name(r),
                r.repository,
                r.time
            );
        }
    }
    if !snap.orders.is_empty() {
        let _ = writeln!(o, "\nOrdres du chef d'orchestre :");
        for ord in &snap.orders {
            let _ = writeln!(
                o,
                "  {:>4}  {:<11} {}",
                ord.id,
                ord.status.label(),
                ord.label
            );
        }
    }
    if snap.open_questions > 0 {
        let _ = writeln!(
            o,
            "{} question(s) des agents attendent votre réponse (orchestratix questions).",
            snap.open_questions
        );
    }
    if !snap.feed.is_empty() {
        let _ = writeln!(o, "\nFil d'actualité :");
        for f in snap.feed.iter().take(8) {
            let note = f.note.lines().next().unwrap_or("");
            let _ = writeln!(o, "  {} {} {note}", f.time, f.reference());
        }
    }
    if let Some(rss) = m.self_rss {
        let _ = writeln!(o, "\n(cette commande : {} de RAM)", megabytes(rss));
    }
    o
}

fn ticket(store: &mut Store, cmd: TicketCommand) -> Result {
    match cmd {
        TicketCommand::Creer {
            titre,
            depot,
            description,
            criteres,
            priorite,
            exigences,
            anomalie,
        } => {
            if RepoRef::parse(&depot).is_none() {
                return Err(
                    format!("dépôt « {depot} » invalide : attendu proprietaire/nom").into(),
                );
            }
            let t = store.create_ticket(NewTicket {
                title: titre,
                description,
                acceptance_criteria: criteres,
                priority: priorite.into(),
                repository: Some(depot.clone()),
                anomaly: anomalie,
                ..Default::default()
            })?;
            for r in &exigences {
                if store.requirement(*r)?.repository != depot {
                    return Err(format!("l'exigence {r} n'est pas celle du dépôt {depot}").into());
                }
            }
            store.link_ticket_requirements(t.id, &exigences)?;
            println!("Ticket {} créé : {}", t.reference(), t.title);
        }
        TicketCommand::Liste => {
            // Les numéros ne valent que dans un projet : seuls ceux du
            // projet choisi sont listés.
            let project = chosen_project();
            let tickets: Vec<_> = store
                .tickets()?
                .into_iter()
                .filter(|t| project.is_none() || t.repository == project)
                .collect();
            if let Some(p) = &project {
                println!("Projet {p}");
            }
            if tickets.is_empty() {
                println!(
                    "Aucun ticket. Exemple : orchestratix ticket creer \"Afficher le score\" --depot hugo/jeu"
                );
            }
            for t in tickets {
                let pr = t
                    .pull_request
                    .map(|n| format!("PR {n}"))
                    .unwrap_or_default();
                let kind = if t.goal && t.parent.is_some() {
                    "global".to_string()
                } else if t.goal {
                    "objectif".to_string()
                } else if t.anomaly {
                    "anomalie".to_string()
                } else {
                    t.parent
                        .map(|p| format!("↳ {}", store.reference(p)))
                        .unwrap_or_default()
                };
                println!(
                    "{:>5}  {:<10} {:<8} {:<9} {:<40} {pr}",
                    t.number,
                    t.status().label(),
                    t.priority.label(),
                    kind,
                    t.title
                );
            }
        }
        TicketCommand::Abandonner { tickets, tous } => {
            let ids: Vec<TicketId> = if tous {
                let project = chosen_project();
                store
                    .tickets()?
                    .into_iter()
                    .filter(|t| !t.status().is_final())
                    .filter(|t| project.is_none() || t.repository == project)
                    .map(|t| t.id)
                    .collect()
            } else {
                tickets
                    .into_iter()
                    .map(|n| ticket_number(store, n))
                    .collect::<Result<_>>()?
            };
            if ids.is_empty() {
                return Err("aucun ticket à abandonner (donnez des numéros ou --tous)".into());
            }
            for id in ids {
                let mut t = store.ticket(id)?;
                if t.status().is_final() {
                    println!("Ticket {} déjà {}.", t.reference(), t.status());
                    continue;
                }
                store.transition(
                    &mut t,
                    TicketStatus::Abandoned,
                    "Abandonné par le chef d'orchestre",
                )?;
                println!("Ticket {} abandonné : {}", t.reference(), t.title);
            }
            println!(
                "Lancez « orchestratix menage » pour fermer leurs PR et supprimer leurs branches."
            );
        }
        TicketCommand::Voir { ticket } => {
            let t = store.ticket(ticket_number(store, ticket)?)?;
            println!("Ticket {} : {}", t.reference(), t.title);
            println!("État : {}   Priorité : {}", t.status(), t.priority);
            if t.goal {
                println!("Objectif, découpé en : {}", {
                    let kids = store.children(t.id)?;
                    if kids.is_empty() {
                        "(pas encore découpé)".to_string()
                    } else {
                        kids.iter()
                            .map(|k| k.reference())
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                });
            }
            if let Some(p) = t.parent {
                println!("Issu de : {}", store.reference(p));
            }
            if let Some(r) = &t.repository {
                println!("Dépôt : {r}");
            }
            if let Some(b) = &t.branch {
                println!("Branche : {b}");
            }
            if let Some(n) = t.pull_request {
                println!("Pull request : n° {n}");
            }
            let reqs = store.ticket_requirements(t.id)?;
            if !reqs.is_empty() {
                println!(
                    "Exigences : {}",
                    reqs.iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            if !t.description.is_empty() {
                println!("\n{}", t.description);
            }
            if !t.acceptance_criteria.is_empty() {
                println!("\nCritères d'acceptation :");
                for c in &t.acceptance_criteria {
                    println!("  - {c}");
                }
            }
            println!("\nJournal :");
            for e in store.events(t.id)? {
                let status = e.status.map(|s| format!("[{s}] ")).unwrap_or_default();
                println!("  {}  {status}{}", e.at, e.note);
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
enum Mode {
    Develop,
    Review,
    Test,
    Cycle {
        merge: bool,
    },
    Plan,
    Frame,
    Unblock,
    Team {
        limit: Option<usize>,
        depots: Vec<String>,
    },
}

fn agents(
    base: Option<PathBuf>,
    ollama: &str,
    forge: &ForgeArgs,
    team: &TeamArgs,
    ticket: u64,
    mode: Mode,
) -> Result {
    let path = db_path(base)?;
    let mut store = open_store(Some(path.clone()))?;
    let ticket = match mode {
        Mode::Team { .. } => TicketId(0),
        _ => ticket_number(&store, ticket)?,
    };
    let observer = gpu_observer(&path)?;
    let meter = match &mode {
        Mode::Team { depots, .. } => Some((
            energy_meter(&path)?,
            ci_watcher(&path, forge.client()?, depots.clone())?,
        )),
        _ => None,
    };
    let work = run_agents(ollama, forge, team, &mut store, ticket, mode, observer);
    runtime().block_on(async {
        match meter {
            // Le compteur et la veille de la CI tournent tant que l'équipe
            // travaille.
            Some((meter, ci)) => tokio::select! {
                r = work => r,
                () = meter => unreachable!("le compteur ne s'arrête jamais"),
                () = ci => unreachable!("la veille de la CI ne s'arrête jamais"),
            },
            None => work.await,
        }
    })
}

/// Compteur d'énergie de la séance : un relevé de la machine toutes les
/// 10 secondes, cumulé dans la base (estimation, voir orchestratix-view).
fn energy_meter(path: &std::path::Path) -> Result<impl Future<Output = ()> + use<>> {
    let mut log = Store::open(path)?;
    let mut sampler =
        orchestratix_view::MachineSampler::new(path.parent().unwrap_or(path).to_path_buf());
    Ok(async move {
        loop {
            sampler.sample();
            if let Err(e) = log.add_team_energy(sampler.take_energy_wh()) {
                eprintln!("Énergie non enregistrée : {e}");
            }
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        }
    })
}

/// Veille de la CI : toutes les 30 secondes, l'état de la CI de la branche
/// principale et de chaque PR ouverte des dépôts connus, noté dans la base
/// pour l'interface et `etat`. Lecture seule : rien n'est écrit dans Forgejo.
fn ci_watcher(
    path: &std::path::Path,
    forge: ForgejoClient,
    depots: Vec<String>,
) -> Result<impl Future<Output = ()> + use<>> {
    let mut log = Store::open(path)?;
    Ok(async move {
        // Dernière erreur signalée par dépôt, pour ne pas la répéter.
        let mut reported: HashMap<String, String> = HashMap::new();
        loop {
            for repository in known_repositories(&log, &depots).unwrap_or_default() {
                let result = watch_ci(&forge, &mut log, &repository).await;
                match result {
                    Ok(()) => {
                        reported.remove(&repository);
                    }
                    Err(e) => {
                        let e = e.to_string();
                        if reported.get(&repository) != Some(&e) {
                            eprintln!("CI de {repository} illisible : {e}");
                            reported.insert(repository, e);
                        }
                    }
                }
            }
            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        }
    })
}

/// Relève la CI d'un dépôt : branche principale puis PR ouvertes.
async fn watch_ci(forge: &ForgejoClient, log: &mut Store, repository: &str) -> Result {
    use orchestratix_store::{CiRecord, MAIN_BRANCH};
    let Some(repo) = RepoRef::parse(repository) else {
        return Ok(());
    };
    let tickets: HashMap<u64, (TicketId, String)> = log
        .tickets()?
        .into_iter()
        .filter(|t| t.repository.as_deref() == Some(repository))
        .filter_map(|t| t.pull_request.map(|n| (n, (t.id, t.title.clone()))))
        .collect();
    let info = forge.repository(&repo).await?;
    let mut heads = Vec::new();
    if let Some(sha) = forge.branch_head(&repo, &info.default_branch).await? {
        heads.push((MAIN_BRANCH, None, info.default_branch.clone(), sha));
    }
    let open = forge.open_pull_requests(&repo).await?;
    for (number, branch) in &open {
        let pr = forge.pull_request(&repo, *number).await?;
        let (ticket, title) = match tickets.get(number) {
            Some((id, title)) => (Some(*id), title.clone()),
            None => (None, branch.clone()),
        };
        heads.push((*number, ticket, title, pr.head_sha));
    }
    for (pull_request, ticket, title, sha) in heads {
        let status = forge.ci_status(&repo, &sha).await?;
        let (state, detail, url) = ci_summary(&status);
        log.record_ci(&CiRecord {
            repository: repository.to_string(),
            pull_request,
            ticket,
            title,
            sha,
            state,
            detail,
            url,
            time: String::new(),
        })?;
    }
    let numbers: Vec<u64> = open.iter().map(|(n, _)| *n).collect();
    log.forget_ci(repository, &numbers)?;
    Ok(())
}

/// Verdict, vérifications à regarder (en échec, sinon en cours) et lien vers
/// le journal de la première.
fn ci_summary(
    status: &orchestratix_forgejo::CiStatus,
) -> (orchestratix_store::CiVerdict, String, String) {
    use orchestratix_forgejo::CiState;
    use orchestratix_store::CiVerdict;
    let state = match status.state {
        CiState::None => CiVerdict::None,
        CiState::Pending => CiVerdict::Pending,
        CiState::Success => CiVerdict::Success,
        CiState::Failure => CiVerdict::Failure,
    };
    let wanted: &[&str] = match state {
        CiVerdict::Failure => &["failure", "error"],
        CiVerdict::Pending => &["pending"],
        _ => &[],
    };
    let shown: Vec<_> = status
        .checks
        .iter()
        .filter(|c| wanted.contains(&c.status.as_str()))
        .collect();
    let detail = shown
        .iter()
        .map(|c| c.context.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let url = shown
        .first()
        .or(status.checks.first().as_ref())
        .map(|c| c.target_url.clone())
        .unwrap_or_default();
    (state, detail, url)
}

/// Observateur de la file GPU : note son activité dans la base, par sa
/// propre connexion, pour l'interface et `etat`.
fn gpu_observer(path: &std::path::Path) -> Result<impl FnMut(&QueueEvent) + Send + 'static> {
    let mut log = Store::open(path)?;
    Ok(move |e: &QueueEvent| {
        let r = match e {
            QueueEvent::Started { model, waiting } => log.gpu_started(model, *waiting),
            QueueEvent::Finished {
                model,
                waiting,
                completion_tokens,
                duration,
                ..
            } => log.gpu_finished(model, *waiting, *completion_tokens, duration.as_secs_f64()),
        };
        if let Err(err) = r {
            eprintln!("Activité GPU non enregistrée : {err}");
        }
    })
}

/// L'équipe au complet, qui partage une seule file d'attente GPU : un seul
/// modèle chargé à la fois.
struct Crew<'a, E: orchestratix_core::Engine> {
    queue: &'a GpuQueue<E>,
    forge: Accounts,
    dev: DeveloperConfig,
    reviewer: ReviewerConfig,
    tester: TesterConfig,
    manager: ManagerConfig,
    architect: ManagerConfig,
    game_designer: ManagerConfig,
    dev_lead: ManagerConfig,
    test_team: ManagerConfig,
    quality: ManagerConfig,
}

async fn run_agents(
    ollama: &str,
    forge: &ForgeArgs,
    team: &TeamArgs,
    store: &mut Store,
    id: TicketId,
    mode: Mode,
    observer: impl FnMut(&QueueEvent) + Send + 'static,
) -> Result {
    let accounts = forge.accounts()?;
    if matches!(mode, Mode::Team { .. }) {
        forge.show_accounts();
    }
    let (queue, worker) = GpuQueue::new(ollama_client(ollama), QueueConfig::default());
    let worker = worker.observe(observer);
    let work = async move {
        let crew = Crew {
            queue: &queue,
            forge: accounts,
            dev: team.developer(),
            reviewer: team.reviewer(),
            tester: team.tester(),
            manager: team.manager(),
            architect: team.architect(),
            game_designer: team.game_designer(),
            dev_lead: team.dev_lead(),
            test_team: team.test_team(),
            quality: team.quality(),
        };
        let result = match mode {
            Mode::Develop => develop(&crew, store, id).await,
            Mode::Review => review(&crew, store, id).await.map(|_| ()),
            Mode::Test => test(&crew, store, id).await.map(|_| ()),
            Mode::Cycle { merge } => cycle(&crew, store, id, merge).await,
            Mode::Plan => plan(&crew, store, id).await,
            Mode::Frame => frame(&crew, store, id, false).await.map(|_| ()),
            Mode::Unblock => unblock(&crew, store, id).await.map(|_| ()),
            Mode::Team { limit, depots } => run_team(&crew, store, limit, &depots).await,
        };
        // La file se ferme quand plus personne ne la tient : le travailleur
        // GPU s'arrête alors.
        drop(crew);
        drop(queue);
        result
    };
    let (result, ()) = tokio::join!(work, worker.run());
    result
}

/// Enchaîne les agents sur un ticket jusqu'à la fusion (ou la PR prête si
/// `merge` est faux), au blocage ou à l'escalade au chef de projet.
async fn cycle<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
    merge: bool,
) -> Result {
    // TDD : tests d'abord, puis le code, la CI, la relecture, et la fusion
    // dès que tout est vert. Chaque renvoi (CI ou relecture) compte : au-delà
    // du maximum, le ticket est déjà escaladé au chef de projet.
    for _ in 0..=Ticket::MAX_REVIEW_REJECTIONS + 1 {
        if orchestratix_agents::needs_tests_first(&store.ticket(id)?) {
            write_tests(crew, store, id).await?;
        }
        if store.ticket(id)?.status() != TicketStatus::InReview {
            develop(crew, store, id).await?;
        }
        let t = store.ticket(id)?;
        if t.status() == TicketStatus::Done {
            println!("Ticket {id} terminé.", id = store.reference(id));
            break;
        }
        if t.tested_commit.is_none() {
            let Some(o) = test(crew, store, id).await? else {
                continue;
            };
            if o.escalated {
                break;
            }
            if o.verdict != TestVerdict::Passed {
                continue;
            }
        }
        if store.ticket(id)?.approved_commit.is_none() {
            let r = review(crew, store, id).await?;
            if r.escalated {
                break;
            }
            if r.verdict != Verdict::Approved {
                continue;
            }
        }
        if !merge {
            println!(
                "Ticket {id} : pull request testée et approuvée, prête à être fusionnée.",
                id = store.reference(id)
            );
            break;
        }
        // Intégration au fil de l'eau : chaque ticket vert part dans main.
        if integrate(&crew.forge.integrator, store, id).await? {
            break;
        }
    }
    Ok(())
}

async fn plan<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result {
    // Un ticket global (issu du cadrage) revient au responsable dev.
    let global = store.ticket(id)?.parent.is_some();
    let (who, config, forge) = if global {
        ("Responsable dev", &crew.dev_lead, &crew.forge.dev_lead)
    } else {
        ("Chef de projet", &crew.manager, &crew.forge.manager)
    };
    eprintln!(
        "{who} ({}) : découpage de {id}…",
        config.model,
        id = store.reference(id)
    );
    let plan =
        orchestratix_agents::manager::plan_goal(crew.queue, forge, store, id, config).await?;
    println!("{who} : {}", plan.summary);
    print_tickets(store, &plan.tickets)?;
    eprintln!(
        "  [{} tokens lus, {} générés]",
        plan.prompt_tokens, plan.completion_tokens
    );
    synchronize(&crew.forge.manager, store, &[], false).await;
    println!("Lancez « orchestratix equipe » pour faire travailler l'équipe.");
    Ok(())
}

fn print_tickets(store: &Store, ids: &[TicketId]) -> Result {
    for id in ids {
        let t = store.ticket(*id)?;
        println!("  {} {}", t.reference(), t.title);
        for c in &t.acceptance_criteria {
            println!("      - {c}");
        }
    }
    Ok(())
}

async fn unblock<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result<Resolution> {
    eprintln!(
        "Le chef de projet ({}) reprend le ticket bloqué {id}…",
        crew.manager.model,
        id = store.reference(id)
    );
    let r = orchestratix_agents::manager::resolve_blocked(
        crew.queue,
        &crew.forge.manager,
        store,
        id,
        &crew.manager,
    )
    .await?;
    match &r {
        Resolution::Restarted {
            closed_pull_request,
            rewritten,
            reason,
        } => {
            let pr = closed_pull_request
                .map(|n| format!(", PR n° {n} fermée"))
                .unwrap_or_default();
            let what = if *rewritten { " et réécrit" } else { "" };
            println!(
                "Chef de projet : ticket {id} relancé{what}{pr} ({reason}).",
                id = store.reference(id)
            );
        }
        Resolution::Split { into, reason } => {
            println!(
                "Chef de projet : ticket {id} redécoupé ({reason}) :",
                id = store.reference(id)
            );
            print_tickets(store, into)?;
        }
        Resolution::Planned(plan) => {
            println!(
                "Chef de projet : objectif {id} découpé. {}",
                plan.summary,
                id = store.reference(id)
            );
            print_tickets(store, &plan.tickets)?;
        }
    }
    Ok(r)
}

/// Fait travailler l'équipe jusqu'à ce qu'il ne reste rien à faire sans le chef d'orchestre.
/// Qui travaille est noté dans la base, pour l'interface et `etat`.
async fn run_team<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    limit: Option<usize>,
    depots: &[String],
) -> Result {
    store.start_team(std::process::id())?;
    let result = team_session(crew, store, limit, depots).await;
    store.stop_team()?;
    result
}

async fn team_session<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    limit: Option<usize>,
    depots: &[String],
) -> Result {
    use orchestratix_agents::manager::{self, Step};
    // Un ticket qui demande trop d'actions pendant une même séance est mis de
    // côté, pour ne jamais tourner en rond. Au-delà d'un certain nombre
    // d'échecs de suite, une panne (Ollama, Forgejo) est plus probable qu'un
    // ticket difficile : l'équipe s'arrête. Les deux sont dans config.toml.
    let max_actions_per_ticket = settings().actions_per_ticket();
    let max_failures_in_a_row = settings().failures_in_a_row();
    let mut failures = 0;
    let mut actions: HashMap<TicketId, usize> = HashMap::new();
    let mut skip: HashSet<TicketId> = HashSet::new();
    let mut started: HashSet<TicketId> = HashSet::new();
    let done_count = |store: &Store| -> Result<usize> {
        Ok(store
            .tickets()?
            .iter()
            .filter(|t| t.status() == TicketStatus::Done)
            .count())
    };
    let mut done_at_round_start = done_count(store)?;
    // Dépôts où il reste peut-être des branches ou des PR à ranger : tous au
    // démarrage, puis ceux où une action en a laissé.
    synchronize(&crew.forge.manager, store, depots, false).await;
    let mut untidy: BTreeSet<String> = known_repositories(store, depots)
        .unwrap_or_default()
        .into_iter()
        .collect();
    let mut project = None;
    loop {
        // Le chef d'orchestre a pu changer de projet depuis la page web ou la fenêtre :
        // l'équipe passe au nouveau à l'action suivante.
        let now = current_project();
        if now != project {
            if let Some(p) = &now {
                println!("Chef de projet : l'équipe travaille sur le projet {p}.");
            }
            project = now;
        }
        // Forgejo d'abord : tickets ouverts ou fermés à la main par le chef d'orchestre,
        // dans le projet en cours aussi s'il vient d'être choisi.
        let mut synced = depots.to_vec();
        synced.extend(project.clone());
        synchronize(&crew.forge.manager, store, &synced, false).await;
        for goal in manager::close_finished_goals(store)? {
            println!(
                "Chef de projet : objectif {goal} atteint.",
                goal = store.reference(goal)
            );
        }
        // Les ordres du chef d'orchestre passent d'abord, avant ce que le chef de projet
        // avait prévu.
        let mut order_id = None;
        if let Some(order) = store.take_order()? {
            match manager::order_step(store, &order)? {
                Some(step) => {
                    println!("Ordre {} du chef d'orchestre : {}.", order.id, order.label);
                    order_id = Some((order.id, step));
                }
                None => {
                    println!(
                        "Ordre {} du chef d'orchestre ({}) : plus rien à faire pour ce ticket.",
                        order.id, order.label
                    );
                    store.finish_order(order.id, false, "plus rien à faire pour ce ticket")?;
                    continue;
                }
            }
        }
        let from_order = order_id.is_some();
        // Après chaque action, la main revient au chef de projet.
        let next = match order_id.as_ref() {
            Some((_, step)) => Some(step.clone()),
            None => {
                // Seul le projet en cours avance ; les autres attendent que le chef d'orchestre
                // y revienne.
                let mut skip = skip.clone();
                skip.extend(manager::outside_project(store, project.as_deref())?);
                let untidy: BTreeSet<String> = untidy
                    .iter()
                    .filter(|r| project.as_deref() == Some(r.as_str()))
                    .cloned()
                    .collect();
                manager::next_step(store, &skip, &untidy)?
            }
        };
        let Some(step) = next else {
            // Des tickets mis de côté et du travail fusionné depuis le début
            // du tour : nouveau tour, ils sont repris (rien ne reste bloqué).
            let done = done_count(store)?;
            if !skip.is_empty() && done > done_at_round_start {
                println!(
                    "\nChef de projet : nouveau tour, je reprends les {} ticket(s) mis de côté.",
                    skip.len()
                );
                skip.clear();
                actions.clear();
                done_at_round_start = done;
                continue;
            }
            break;
        };
        if !from_order && let Some(id) = step.ticket() {
            let is_task = !matches!(
                step,
                Step::Plan(_)
                    | Step::Split(_)
                    | Step::Frame(_)
                    | Step::Qualify(_)
                    | Step::Design(..)
                    | Step::ReviewDossier(..)
                    | Step::ReviewVerifications(_)
                    | Step::Unblock(_)
                    | Step::PlanVerification(_)
                    | Step::Campaign(_)
            );
            if is_task && !started.contains(&id) && limit.is_some_and(|l| started.len() >= l) {
                println!("Limite de {} ticket(s) atteinte.", started.len());
                break;
            }
            let n = actions.entry(id).or_default();
            *n += 1;
            if *n > max_actions_per_ticket {
                store.add_note(
                    id,
                    "Chef de projet : ticket mis de côté pour cette séance (trop d'actions)",
                )?;
                skip.insert(id);
                continue;
            }
            if is_task && started.insert(id) {
                println!(
                    "\n=== Ticket {id} : {} ===",
                    store.ticket(id)?.title,
                    id = store.reference(id)
                );
            }
        }
        let described = step.describe(store);
        println!("Chef de projet : {described}.");
        store.begin_step(step.role(), step.ticket(), &described)?;
        let before = step.ticket().map(|id| store.ticket(id)).transpose()?;
        let result = match &step {
            Step::Tidy(repo) => {
                tidy(
                    &crew.forge.janitor,
                    store,
                    std::slice::from_ref(repo),
                    false,
                    false,
                )
                .await;
                security(&crew.forge.janitor, store, std::slice::from_ref(repo)).await;
                untidy.remove(repo);
                Ok(())
            }
            Step::Unblock(id) => unblock(crew, store, *id).await.map(|_| ()),
            Step::Plan(id) | Step::Split(id) => plan(crew, store, *id).await,
            Step::Frame(id) => frame(crew, store, *id, false).await.map(|_| ()),
            Step::Qualify(id) => frame(crew, store, *id, true).await.map(|_| ()),
            Step::ReviewVerifications(id) => review_verifications(crew, store, *id).await,
            Step::Design(kind, id) => design(crew, store, *kind, *id).await,
            Step::ReviewDossier(kind, id) => {
                review_dossier(crew, store, orchestratix_agents::dossier::spec(*kind), *id).await
            }
            Step::PlanVerification(id) => plan_verification(crew, store, *id).await,
            Step::Campaign(id) => campaign(crew, store, *id).await,
            Step::WriteTests(id) => write_tests(crew, store, *id).await,
            Step::Develop(id) => develop(crew, store, *id).await,
            Step::CheckCi(id) => test(crew, store, *id).await.map(|_| ()),
            Step::Review(id) => review(crew, store, *id).await.map(|_| ()),
            Step::Integrate(id) => integrate(&crew.forge.integrator, store, *id)
                .await
                .map(|_| ()),
        };
        store.end_step()?;
        if let Some((id, _)) = order_id {
            match &result {
                Ok(()) => store.finish_order(id, true, "")?,
                Err(e) => store.finish_order(id, false, &e.to_string())?,
            }
        }
        let Some(before) = before else {
            continue;
        };
        let id = before.id;
        let after = store.ticket(id)?;
        // Fusion, relance, redécoupage ou abandon : des branches ou des PR
        // ne servent plus, le ménage passe tout de suite.
        let left_overs = after.status().is_final()
            || (before.pull_request.is_some() && after.pull_request != before.pull_request)
            || (before.branch.is_some() && after.branch != before.branch);
        if left_overs && let Some(repo) = &after.repository {
            untidy.insert(repo.clone());
        }
        // Campagne qui attend la CI ou le chef d'orchestre, plan incomplet : on n'y revient
        // pas dans la même séance.
        let still_pending = match &step {
            Step::Campaign(id) => {
                orchestratix_agents::test_team::globals_to_check(store)?.contains(id)
            }
            Step::PlanVerification(id) => {
                orchestratix_agents::test_team::objectives_to_verify(store)?.contains(id)
            }
            _ => false,
        };
        if still_pending {
            skip.insert(id);
        }
        match result {
            Ok(()) => {
                failures = 0;
                // Ticket bloqué qui attend le chef d'orchestre, ou objectif impossible à
                // découper : le chef de projet ne le reprend pas en boucle.
                if matches!(step, Step::Unblock(_) | Step::Plan(_) | Step::Split(_))
                    && matches!(after.status(), TicketStatus::Blocked)
                {
                    skip.insert(id);
                }
            }
            // Ticket bloqué : le chef de projet le reprend à l'action suivante.
            Err(e) if after.status() == TicketStatus::Blocked => {
                failures = 0;
                eprintln!("Ticket {id} bloqué : {e}", id = store.reference(id));
                if matches!(step, Step::Unblock(_) | Step::Plan(_) | Step::Split(_)) {
                    skip.insert(id);
                }
            }
            // Un agent a posé une question au chef d'orchestre : le ticket attend sa
            // réponse, ce n'est pas une panne.
            Err(e) if orchestratix_agents::questions::waiting(store, id)? => {
                failures = 0;
                println!("Ticket {id} : {e}.", id = store.reference(id));
            }
            Err(e) => {
                // Une erreur sur un ticket ne doit pas arrêter l'équipe : il
                // est mis de côté pour cette séance et l'équipe continue.
                failures += 1;
                if failures >= max_failures_in_a_row {
                    return Err(e);
                }
                eprintln!(
                    "Ticket {id} mis de côté pour cette séance : {e}",
                    id = store.reference(id)
                );
                store.add_note(
                    id,
                    &format!("Chef de projet : ticket mis de côté pour cette séance ({e})"),
                )?;
                skip.insert(id);
            }
        }
    }
    synchronize(&crew.forge.manager, store, depots, false).await;
    tidy(&crew.forge.janitor, store, depots, false, false).await;
    // Tickets bloqués ou mis de côté : repris à la prochaine séance, jamais
    // laissés au chef d'orchestre.
    let later: Vec<Ticket> = store
        .tickets()?
        .into_iter()
        .filter(|t| {
            !t.status().is_final() && (t.status() == TicketStatus::Blocked || skip.contains(&t.id))
        })
        .collect();
    let framing = orchestratix_agents::framing::framed_goals(store)?;
    for (id, phase) in &framing {
        use orchestratix_agents::framing::Phase;
        match phase {
            Phase::AwaitingAnswers(q) => println!(
                "\nObjectif {id} : {} question(s) attendent votre réponse (orchestratix questions).",
                q.len(),
                id = store.reference(*id)
            ),
            Phase::AwaitingBaseline(r) => println!(
                "\nObjectif {id} : {} exigence(s) attendent votre validation (orchestratix exigence liste, puis exigence valider).",
                r.len(),
                id = store.reference(*id)
            ),
            _ => {}
        }
    }
    let mut waiting_dossiers = false;
    for kind in orchestratix_store::DossierKind::ALL {
        let spec = orchestratix_agents::dossier::spec(kind);
        for id in orchestratix_agents::dossier::questions_waiting(store, spec.author)? {
            waiting_dossiers = true;
            println!(
                "\nObjectif {id} : {} attend vos réponses à ses questions (orchestratix questions).",
                spec.author_name,
                id = store.reference(id)
            );
        }
        for id in orchestratix_agents::dossier::awaiting_conductor(store, kind)? {
            waiting_dossiers = true;
            println!(
                "\nObjectif {id} : {}",
                dossier_waiting_line(store, spec, id)?,
                id = store.reference(id)
            );
        }
    }
    for repo in known_repositories(store, depots).unwrap_or_default() {
        for a in orchestratix_agents::release::ready_versions(store, &repo).unwrap_or_default() {
            println!(
                "\nVersion {} de {repo} prête pour la recette : orchestratix recette --depot {repo} --version {}.",
                a.version, a.version
            );
        }
    }
    if !later.is_empty() {
        println!(
            "\nTickets mis de côté pendant cette séance (aucun progrès au dernier tour), repris automatiquement à la prochaine (orchestratix equipe) :"
        );
        for t in &later {
            println!("  {} {}", t.reference(), t.title);
        }
    }
    if later.is_empty()
        && !waiting_dossiers
        && framing.iter().all(|(_, p)| !p.waits_for_conductor())
    {
        println!("\nPlus rien à faire : tous les tickets sont terminés.");
    }
    Ok(())
}

/// Synchronise avec Forgejo les dépôts connus et ceux de `extra`. Une erreur
/// est affichée sans arrêter l'équipe. Renvoie faux si un dépôt a échoué.
async fn synchronize(
    forge: &ForgejoClient,
    store: &mut Store,
    extra: &[String],
    verbose: bool,
) -> bool {
    let Some(repos) = known_repositories(store, extra) else {
        return false;
    };
    let mut ok = true;
    for repo in repos {
        match orchestratix_agents::sync::sync_repository(forge, store, &repo).await {
            Ok(r) => {
                for id in &r.imported {
                    println!(
                        "Forgejo ({repo}) : ticket {id} importé.",
                        id = store.reference(*id)
                    );
                }
                for id in &r.closed_by_hand {
                    println!(
                        "Forgejo ({repo}) : ticket {id} fermé à la main, abandonné.",
                        id = store.reference(*id)
                    );
                }
                for d in &r.dossiers {
                    use orchestratix_agents::dossier::{ConductorDecision, spec};
                    match d {
                        ConductorDecision::Approved(kind, id) => {
                            let s = spec(*kind);
                            println!(
                                "Forgejo ({repo}) : {} de l'objectif {id} validé par le chef d'orchestre, {}.",
                                s.document,
                                s.next,
                                id = store.reference(*id)
                            )
                        }
                        ConductorDecision::Rejected(kind, id, _) => {
                            let s = spec(*kind);
                            println!(
                                "Forgejo ({repo}) : {} de l'objectif {id} refusé par le chef d'orchestre, {} le reprend.",
                                s.document,
                                s.author_name,
                                id = store.reference(*id)
                            )
                        }
                    }
                }
                if verbose {
                    println!(
                        "Forgejo ({repo}) : {} ticket(s) publié(s), {} mis à jour, {} importé(s).",
                        r.published.len(),
                        r.updated,
                        r.imported.len()
                    );
                }
            }
            Err(orchestratix_agents::sync::SyncError::Forge(e)) if e.is_not_found() => {
                forget_missing_repository(&repo);
            }
            Err(e) => {
                eprintln!("Synchronisation de {repo} avec Forgejo impossible : {e}");
                ok = false;
            }
        }
    }
    ok
}

/// Dépôts introuvables dans Forgejo pendant cette séance (supprimés ou mal
/// nommés) : signalés une fois, puis ignorés.
static MISSING_REPOSITORIES: std::sync::Mutex<BTreeSet<String>> =
    std::sync::Mutex::new(BTreeSet::new());

fn forget_missing_repository(repo: &str) {
    let mut missing = MISSING_REPOSITORIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if missing.insert(repo.to_string()) {
        eprintln!(
            "Dépôt {repo} introuvable dans Forgejo (supprimé ou mal nommé) : ignoré. \
Vérifiez ORCHESTRATIX_DEPOT (nouveau terminal après ./installer.sh)."
        );
    }
}

/// Dépôts connus de la base, plus ceux passés en option.
fn known_repositories(store: &Store, extra: &[String]) -> Option<Vec<String>> {
    let mut repos: Vec<String> = extra
        .iter()
        .map(|d| d.trim().to_string())
        .filter(|d| !d.is_empty())
        .collect();
    match store.tickets() {
        Ok(tickets) => repos.extend(tickets.into_iter().filter_map(|t| t.repository)),
        Err(e) => {
            eprintln!("Liste des dépôts impossible : {e}");
            return None;
        }
    }
    repos.sort();
    repos.dedup();
    let missing = MISSING_REPOSITORIES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    repos.retain(|r| !missing.contains(r));
    Some(repos)
}

/// Passe l'agent de ménage sur les dépôts connus. Renvoie faux en cas d'échec.
async fn tidy(
    forge: &ForgejoClient,
    store: &Store,
    extra: &[String],
    dry_run: bool,
    verbose: bool,
) -> bool {
    let Some(repos) = known_repositories(store, extra) else {
        return false;
    };
    let verb = if dry_run { "fermerait" } else { "ferme" };
    let mut ok = true;
    for repo in repos {
        match orchestratix_agents::janitor::tidy_repository(forge, store, &repo, dry_run).await {
            Ok(r) => {
                for (n, reason) in &r.closed_pull_requests {
                    println!("Ménage ({repo}) : {verb} la pull request n° {n} ({reason}).");
                }
                for b in &r.deleted_branches {
                    let verb = if dry_run { "supprimerait" } else { "supprime" };
                    println!("Ménage ({repo}) : {verb} la branche {b}.");
                }
                for (n, reason) in &r.closed_issues {
                    println!("Ménage ({repo}) : {verb} le ticket Forgejo n° {n} ({reason}).");
                }
                if verbose && r.is_empty() {
                    println!("Ménage ({repo}) : rien à ranger.");
                }
            }
            Err(orchestratix_agents::janitor::TidyError::Forge(e)) if e.is_not_found() => {
                forget_missing_repository(&repo);
            }
            Err(e) => {
                eprintln!("Ménage de {repo} impossible : {e}");
                ok = false;
            }
        }
    }
    ok
}

fn metriques(store: &Store) -> Result {
    use orchestratix_agents::metrics::{compute, human_duration};
    let m = compute(store)?;
    let ratio = |(a, b): (usize, usize)| match (a * 100 + b / 2).checked_div(b) {
        Some(pct) => format!("{pct} % ({a}/{b})"),
        None => "—".to_string(),
    };
    println!("Objectifs atteints          {}/{}", m.goals.0, m.goals.1);
    println!(
        "Tickets                     {}",
        m.by_status
            .iter()
            .filter(|(_, n)| *n > 0)
            .map(|(s, n)| format!("{n} {}", s.label().to_lowercase()))
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "Délai moyen d'un ticket     {}",
        m.average_lead_time_secs
            .map(human_duration)
            .unwrap_or_else(|| "—".into())
    );
    println!(
        "Approuvés en 1re relecture  {}",
        ratio(m.first_review_approvals)
    );
    println!("Échecs de la CI             {}", ratio(m.ci_failures));
    println!("Tickets passés par Bloqué   {}", m.blocked_once);
    println!(
        "Interventions du chef       {} relance(s), {} redécoupage(s)",
        m.restarts, m.splits
    );
    println!(
        "Questions en dev et en test {} (spécifications à améliorer)",
        m.work_questions
    );
    Ok(())
}

async fn develop<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result {
    let (queue, forge, config) = (crew.queue, &crew.forge.developer, &crew.dev);
    eprintln!(
        "Le développeur ({}) travaille sur le ticket {id}…",
        config.model,
        id = store.reference(id)
    );
    let outcome = orchestratix_agents::work_on_ticket(queue, forge, store, id, config).await?;
    println!("Développeur : {}", outcome.summary);
    println!(
        "  Pull request n° {} {} : {}",
        outcome.pull_request.number,
        if outcome.revised {
            "corrigée"
        } else {
            "ouverte"
        },
        outcome.pull_request.html_url
    );
    println!("  Fichiers : {}", outcome.changed_files.join(", "));
    eprintln!(
        "  [{} tokens lus, {} générés]",
        outcome.prompt_tokens, outcome.completion_tokens
    );
    Ok(())
}

async fn review<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result<orchestratix_agents::ReviewOutcome> {
    let (queue, forge, config) = (crew.queue, &crew.forge.reviewer, &crew.reviewer);
    eprintln!(
        "Le relecteur ({}) relit le ticket {id}…",
        config.model,
        id = store.reference(id)
    );
    let outcome = orchestratix_agents::review_ticket(queue, forge, store, id, config).await?;
    let verdict = match outcome.verdict {
        Verdict::Approved => "approuvée",
        Verdict::ChangesRequested => "changements demandés",
    };
    println!("Relecteur : {verdict}. {}", outcome.summary);
    for p in &outcome.problems {
        println!("  - {p}");
    }
    if outcome.posted == ReviewPosted::AsCommentOnOwnPull {
        eprintln!(
            "  (avis publié en commentaire : Forgejo interdit de relire sa propre PR ; \
donnez au relecteur son propre compte avec ORCHESTRATIX_FORGEJO_TOKEN_RELECTEUR)"
        );
    }
    if outcome.escalated {
        println!("  Ticket bloqué après trop de renvois : à reprendre par le chef de projet.");
    }
    eprintln!(
        "  [{} tokens lus, {} générés]",
        outcome.prompt_tokens, outcome.completion_tokens
    );
    Ok(outcome)
}

/// Testeur : écrit les tests d'abord si le ticket n'en a pas encore, sinon
/// attend le verdict de la CI sur sa pull request.
async fn test<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result<Option<orchestratix_agents::TestOutcome>> {
    if orchestratix_agents::needs_tests_first(&store.ticket(id)?) {
        write_tests(crew, store, id).await?;
        return Ok(None);
    }
    let (forge, config) = (&crew.forge.tester, &crew.tester);
    eprintln!(
        "Le testeur attend la CI du ticket {id}…",
        id = store.reference(id)
    );
    let outcome = orchestratix_agents::check_ci(forge, store, id, config).await?;
    match outcome.verdict {
        TestVerdict::Passed => {
            println!("Testeur : CI au vert, les critères d'acceptation sont vérifiés.")
        }
        TestVerdict::Failed => {
            println!("Testeur : CI en échec, retour au développeur.");
            for c in outcome.checks.iter().filter(|c| c.status != "success") {
                println!("  - {} : {} {}", c.context, c.description, c.target_url);
            }
        }
    }
    if outcome.escalated {
        println!("  Ticket bloqué après trop de renvois : à reprendre par le chef de projet.");
    }
    Ok(Some(outcome))
}

/// TDD : le testeur écrit les tests du ticket avant le code.
async fn write_tests<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result {
    let (queue, forge, config) = (crew.queue, &crew.forge.tester, &crew.tester);
    eprintln!(
        "Le testeur ({}) écrit d'abord les tests du ticket {id}…",
        config.model,
        id = store.reference(id)
    );
    let w = orchestratix_agents::write_tests(queue, forge, store, id, config).await?;
    println!("Testeur : {}", w.summary);
    println!(
        "  Tests : {} (branche {})",
        w.test_files.join(", "),
        w.branch
    );
    eprintln!(
        "  [{} tokens lus, {} générés]",
        w.prompt_tokens, w.completion_tokens
    );
    Ok(())
}

/// Lance l'intégrateur. Renvoie vrai si le cycle est fini (fusion, conflit
/// ou escalade), faux si le ticket repart chez le développeur.
async fn integrate(forge: &ForgejoClient, store: &mut Store, id: TicketId) -> Result<bool> {
    eprintln!(
        "L'intégrateur vérifie le ticket {id}…",
        id = store.reference(id)
    );
    let outcome =
        orchestratix_agents::integrate_ticket(forge, store, id, &integrator_config()).await?;
    use orchestratix_agents::IntegrationOutcome::*;
    Ok(match outcome {
        Merged {
            pull_request,
            updated_first,
        } => {
            if updated_first {
                println!(
                    "Intégrateur : PR n° {pull_request} mise à jour avec la branche principale, CI au vert."
                );
            }
            println!(
                "Intégrateur : PR n° {pull_request} fusionnée. Ticket {id} terminé.",
                id = store.reference(id)
            );
            true
        }
        AlreadyMerged { pull_request } => {
            println!(
                "Intégrateur : PR n° {pull_request} déjà fusionnée. Ticket {id} terminé.",
                id = store.reference(id)
            );
            true
        }
        Conflict { pull_request } => {
            println!(
                "Intégrateur : PR n° {pull_request} en conflit avec la branche principale. Ticket {id} bloqué pour le chef de projet.",
                id = store.reference(id)
            );
            true
        }
        CiFailedAfterUpdate {
            pull_request,
            escalated,
        } => {
            println!(
                "Intégrateur : après mise à jour, la CI échoue sur la PR n° {pull_request} : retour au développeur."
            );
            escalated
        }
    })
}

/// Comptes Forgejo des agents, créés par installer.sh.
const AGENT_ACCOUNTS: [&str; 9] = [
    "developpeur",
    "relecteur",
    "testeur",
    "integrateur",
    "chef-de-projet",
    "game-designer",
    "architecte",
    "responsable-dev",
    "menage",
];

/// Versions de Godot et de GUT des projets (config.toml).
fn godot_setup() -> orchestratix_agents::godot_ci::GodotSetup {
    let s = settings();
    orchestratix_agents::godot_ci::GodotSetup {
        godot: s.godot_version(),
        gut: s.gut_version(),
        run_minutes: s.ci_run_minutes(),
    }
}

/// Intégrateur, avec les attentes de la CI de config.toml.
fn integrator_config() -> orchestratix_agents::IntegratorConfig {
    let mut config = orchestratix_agents::IntegratorConfig::default();
    config.ci.start_timeout = settings().ci_start_timeout();
    config.ci.timeout = settings().ci_timeout();
    config
}

/// Fichier d'environnement d'Orchestratix (jetons et dépôt courant),
/// écrit par installer.sh.
fn settings_file() -> Result<PathBuf> {
    Ok(orchestratix_config::config_dir()
        .ok_or("dossier de configuration introuvable (HOME)")?
        .join("env"))
}

/// Remplace (ou ajoute) la ligne `export NOM=valeur` d'un fichier de réglages.
fn set_setting(text: &str, key: &str, value: &str) -> String {
    let line = format!("export {key}={value}");
    let mut found = false;
    let mut out: Vec<String> = text
        .lines()
        .map(|l| {
            let t = l.trim_start();
            let t = t.strip_prefix("export ").unwrap_or(t).trim_start();
            if t.strip_prefix(key).is_some_and(|r| r.starts_with('=')) {
                found = true;
                line.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        out.push(line);
    }
    out.join("\n") + "\n"
}

/// Écrit le dépôt courant dans le fichier des réglages.
fn save_current_repository(depot: &str) -> Result {
    edit_settings(|text| set_setting(text, "ORCHESTRATIX_DEPOT", depot))
}

/// Réécrit le fichier des réglages.
fn edit_settings(change: impl FnOnce(&str) -> String) -> Result {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let path = settings_file()?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let new = change(&text);
    // Le fichier contient les jetons : lisible par vous seul.
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?
        .write_all(new.as_bytes())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

const CURRENT_REPOSITORY_NOTE: &str = "Pris en compte par la fenêtre, la page web, l'équipe \
déjà lancée (à son action suivante) et les nouveaux terminaux ; dans un terminal déjà ouvert : \
source ~/.config/orchestratix/env.";

/// `orchestratix config` et ses sous-commandes.
fn config_command(action: Option<ConfigCommand>) -> Result {
    let path =
        orchestratix_config::default_path().ok_or("dossier de configuration introuvable (HOME)")?;
    match action {
        None => print!("{}", Settings::load_from(&path)?.report()),
        Some(ConfigCommand::Creer) => {
            let legacy = orchestratix_view::command::load_settings();
            match Settings::create(&path, &legacy)? {
                None => println!("{} : déjà présent, laissé tel quel.", path.display()),
                Some(imported) if imported.is_empty() => println!("{} créé.", path.display()),
                Some(imported) => println!(
                    "{} créé ; repris de l'ancien fichier env : {}.",
                    path.display(),
                    imported.join(", ")
                ),
            }
        }
        Some(ConfigCommand::Lire { cle }) => {
            let config = Settings::load_from(&path)?;
            let entry = config
                .entries()
                .into_iter()
                .find(|e| e.key == cle)
                .ok_or_else(|| orchestratix_config::ConfigError::UnknownKey(cle.clone()))?;
            println!("{}", entry.value);
        }
        Some(ConfigCommand::Modifier { cle, valeur }) => {
            let mut config = Settings::load_from(&path)?;
            config.set(&cle, &valeur)?;
            config.save()?;
            let value = config
                .entries()
                .into_iter()
                .find(|e| e.key == cle)
                .map(|e| e.value)
                .unwrap_or_default();
            println!("{cle} = {value}  ({})", path.display());
            println!("{CONFIG_NOTE}");
        }
        Some(ConfigCommand::Remettre { cle }) => {
            let mut config = Settings::load_from(&path)?;
            config.reset(&cle)?;
            config.save()?;
            println!("{cle} remis à sa valeur par défaut.");
            println!("{CONFIG_NOTE}");
        }
    }
    Ok(())
}

const CONFIG_NOTE: &str = "Pris en compte par les prochaines commandes, la fenêtre et la page \
web. Une équipe déjà lancée garde ses réglages jusqu'à son redémarrage ; l'adresse de la page \
web compte au redémarrage du service (systemctl --user restart orchestratixd).";

async fn choose_model(url: &str, name: &str, role: Option<&str>, default: bool) -> Result {
    let model = if default {
        None
    } else {
        let installed = OllamaClient::new(url).installed_models().await?;
        // « gemma4 » désigne « gemma4:latest », comme dans Ollama.
        let found = installed
            .iter()
            .map(|m| m.name.as_str())
            .find(|m| *m == name || m.strip_suffix(":latest") == Some(name));
        let Some(found) = found else {
            let names: Vec<&str> = installed.iter().map(|m| m.name.as_str()).collect();
            return Err(format!(
                "modèle « {name} » absent d'Ollama (installés : {}) ; ollama pull {name} d'abord",
                if names.is_empty() {
                    "aucun".to_string()
                } else {
                    names.join(", ")
                }
            )
            .into());
        };
        Some(found.to_string())
    };
    let mut config = Settings::load()?;
    config.choose_model(model.as_deref(), role)?;
    config.save()?;
    match (role, &model) {
        (None, Some(m)) => println!("Modèle de tous les agents : {m}"),
        (Some(r), Some(m)) => println!("Modèle du rôle {r} : {m}"),
        (Some(r), None) => println!("Le rôle {r} reprend le modèle dont il hérite."),
        (None, None) => {}
    }
    println!("{CURRENT_MODEL_NOTE}");
    Ok(())
}

const CURRENT_MODEL_NOTE: &str = "Écrit dans ~/.config/orchestratix/config.toml : pris en \
compte par la fenêtre, la page web et les prochaines commandes. Une équipe déjà lancée garde \
l'ancien modèle jusqu'à son redémarrage.";

async fn choose_repository(depot: &str, forge: &ForgeArgs) -> Result {
    let repo = RepoRef::parse(depot)
        .ok_or_else(|| format!("dépôt « {depot} » invalide : attendu proprietaire/nom"))?;
    let info = forge.client()?.repository(&repo).await?;
    save_current_repository(&info.full_name)?;
    println!("Dépôt courant : {}", info.full_name);
    println!("{CURRENT_REPOSITORY_NOTE}");
    Ok(())
}

async fn create_repository(
    base: Option<PathBuf>,
    name: &str,
    goal: Option<&str>,
    priority: orchestratix_core::Priority,
    forge: &ForgeArgs,
) -> Result {
    let valid = !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !valid {
        return Err(format!(
            "nom « {name} » invalide : lettres sans accent, chiffres, - _ . seulement"
        )
        .into());
    }
    // Ouvert avant de toucher à Forgejo, pour ne pas créer un dépôt sans
    // pouvoir y déposer l'objectif.
    let mut store = match goal {
        Some(_) => Some(open_store(base)?),
        None => None,
    };
    let client = forge.client()?;
    let info = client
        .create_repository(name, &project_description(goal.unwrap_or_default()))
        .await?;
    let repo = RepoRef::parse(&info.full_name)
        .ok_or_else(|| format!("nom de dépôt inattendu : {}", info.full_name))?;
    println!("Dépôt créé : {}", info.full_name);
    client
        .commit(
            &repo,
            &orchestratix_forgejo::Commit {
                branch: info.default_branch.clone(),
                new_branch: None,
                message: "Projet Godot 4 vide et tests GUT en CI".into(),
                changes: orchestratix_agents::godot_ci::starter_files(name, &godot_setup()),
            },
        )
        .await?;
    println!(
        "Projet Godot 4 vide et workflow de tests ajoutés sur {}.",
        info.default_branch
    );
    if let Err(e) = client.enable_actions(&repo).await {
        eprintln!("Attention : CI non activée ({e}) : Paramètres du dépôt › Actions.");
    }
    // Étiquettes d'Orchestratix dès la création, dont « question » : les
    // questions des agents y deviennent des tickets assignés au chef d'orchestre, le
    // propriétaire du dépôt.
    if let Err(e) = orchestratix_agents::sync::ensure_labels(&client, &repo).await {
        eprintln!("Attention : étiquettes non créées ({e}) : la synchronisation réessaiera.");
    }
    for account in AGENT_ACCOUNTS {
        if let Err(e) = client.add_collaborator(&repo, account).await {
            eprintln!("Attention : le compte {account} n'a pas pu être ajouté au dépôt ({e}).");
        }
    }
    save_current_repository(&info.full_name)?;
    println!("Dépôt courant : {}", info.full_name);
    if let (Some(text), Some(store)) = (goal, store.as_mut()) {
        let text = text.trim();
        if !text.is_empty() {
            let id =
                orchestratix_agents::manager::create_goal(store, text, &info.full_name, priority)?;
            store.set_framing(id, orchestratix_store::Framing::Interview)?;
            println!(
                "Objectif {id} enregistré : le chef de projet le cadre au prochain tour de l'équipe.",
                id = store.reference(id)
            );
        }
    }
    Ok(())
}

/// Description du dépôt Forgejo d'un nouveau projet : la première ligne des
/// indications du chef d'orchestre, raccourcie.
fn project_description(goal: &str) -> String {
    const MAX: usize = 200;
    let first = goal.lines().map(str::trim).find(|l| !l.is_empty());
    let Some(first) = first else {
        return "Projet de l'équipe d'agents Orchestratix".into();
    };
    if first.chars().count() <= MAX {
        return first.to_string();
    }
    let cut: String = first.chars().take(MAX - 1).collect();
    format!("{}…", cut.trim_end())
}

/// Liste des projets pour `depot liste --tous`.
fn project_list(projects: &[orchestratix_forgejo::Project], current: Option<&str>) -> String {
    let mut out = String::new();
    for p in projects {
        let mark = if Some(p.full_name.as_str()) == current {
            "  (en cours)"
        } else if p.archived {
            "  (archivé)"
        } else {
            ""
        };
        out.push_str(&p.full_name);
        out.push_str(mark);
        if !p.description.is_empty() {
            out.push_str(" : ");
            out.push_str(&p.description);
        }
        out.push('\n');
    }
    out
}

/// Plus de projet en cours : l'équipe attend que le chef d'orchestre en choisisse un. La
/// valeur vide l'emporte sur celle de l'environnement.
fn forget_current_project(depot: &str) -> Result {
    if current_project().as_deref() == Some(depot) {
        edit_settings(|text| set_setting(text, "ORCHESTRATIX_DEPOT", ""))?;
        println!(
            "Plus de projet en cours : l'équipe attend que vous en choisissiez un \
(« depot choisir » ou la page web)."
        );
    }
    Ok(())
}

async fn archive_project(depot: &str, archived: bool, forge: &ForgeArgs) -> Result {
    let repo = RepoRef::parse(depot)
        .ok_or_else(|| format!("dépôt « {depot} » invalide : attendu proprietaire/nom"))?;
    forge.client()?.set_archived(&repo, archived).await?;
    if archived {
        println!("Projet {repo} archivé (lecture seule) : « depot restaurer {repo} » le rouvre.");
        forget_current_project(depot)?;
    } else {
        println!("Projet {repo} restauré : « depot choisir {repo} » pour y remettre l'équipe.");
    }
    Ok(())
}

async fn delete_project(
    base: Option<PathBuf>,
    depot: &str,
    confirmation: &str,
    forge: &ForgeArgs,
) -> Result {
    let repo = RepoRef::parse(depot)
        .ok_or_else(|| format!("dépôt « {depot} » invalide : attendu proprietaire/nom"))?;
    if confirmation.trim() != depot {
        return Err(format!(
            "confirmation « {confirmation} » différente de « {depot} » : rien n'a été effacé"
        )
        .into());
    }
    let mut store = open_store(base)?;
    forge.client()?.delete_repository(&repo).await?;
    println!("Projet {repo} effacé de Forgejo.");
    let abandoned = abandon_project_tickets(&mut store, depot)?;
    if abandoned > 0 {
        println!("{abandoned} ticket(s) en cours abandonné(s) dans Orchestratix.");
    }
    forget_current_project(depot)
}

/// Abandonne les tickets pas encore finis d'un projet effacé.
fn abandon_project_tickets(store: &mut Store, depot: &str) -> Result<usize> {
    let mut n = 0;
    for mut t in store.tickets()? {
        if t.repository.as_deref() == Some(depot) && !t.status().is_final() {
            store.transition(
                &mut t,
                TicketStatus::Abandoned,
                "Projet supprimé par le chef d'orchestre",
            )?;
            n += 1;
        }
    }
    Ok(n)
}

async fn preparer(depot: &str, forge: &ForgeArgs) -> Result {
    let repo = RepoRef::parse(depot)
        .ok_or_else(|| format!("dépôt « {depot} » invalide : attendu proprietaire/nom"))?;
    let client = forge.client()?;
    use orchestratix_agents::godot_ci::{Prepared, prepare_repository};
    match prepare_repository(&client, &repo, &godot_setup()).await? {
        Prepared::Opened(pr) => println!(
            "Pull request n° {} ouverte : {}\nFusionnez-la pour que le testeur puisse s'appuyer sur la CI.",
            pr.number, pr.html_url
        ),
        Prepared::AlreadyPresent => println!("Le dépôt {repo} a déjà le workflow de tests."),
        Prepared::Pending(branch) => println!(
            "Une mise en place attend déjà d'être fusionnée (branche {branch}) : fusionnez sa pull request."
        ),
    }
    Ok(())
}

/// Fait avancer le cadrage d'un objectif d'une étape.
/// Auteur d'un dossier (game designer, architecte) : questions au chef d'orchestre, ou
/// document proposé en PR.
async fn design<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    kind: orchestratix_store::DossierKind,
    id: TicketId,
) -> Result {
    use orchestratix_agents::dossier::{DesignOutcome, spec};
    use orchestratix_store::DossierKind;
    let spec = spec(kind);
    let (forge, config) = match kind {
        DossierKind::Architecture => (&crew.forge.architect, &crew.architect),
        DossierKind::GameDesign => (&crew.forge.game_designer, &crew.game_designer),
    };
    eprintln!(
        "{} ({}) prépare le {} de l'objectif {id}…",
        capitalized(spec.author_name),
        config.model,
        spec.document,
        id = store.reference(id)
    );
    let out = match kind {
        DossierKind::Architecture => {
            orchestratix_agents::architect::design(crew.queue, forge, store, id, config).await?
        }
        DossierKind::GameDesign => {
            orchestratix_agents::game_designer::design(crew.queue, forge, store, id, config).await?
        }
    };
    let d = match out {
        DesignOutcome::Asked(questions) => {
            println!(
                "{} : {} question(s) pour vous.",
                spec.author_label,
                questions.len()
            );
            for q in &questions {
                println!("  - {}", q.text);
            }
            synchronize(&crew.forge.manager, store, &[], false).await;
            println!("{ANSWER_HELP}");
            return Ok(());
        }
        DesignOutcome::Proposed(d) => d,
    };
    match d.pull_request {
        Some(n) => println!(
            "{} : document proposé dans la PR n° {n} (proposition {}), à relire par le chef de projet.",
            spec.author_label, d.proposals
        ),
        None => println!(
            "{} : document proposé sur la branche principale (proposition {}).",
            spec.author_label, d.proposals
        ),
    }
    Ok(())
}

/// Chef de projet : relecture d'un dossier (architecture, …).
async fn review_dossier<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    spec: &orchestratix_agents::dossier::DossierSpec,
    id: TicketId,
) -> Result {
    use orchestratix_agents::dossier::{self, ReviewOutcome};
    eprintln!(
        "Le chef de projet ({}) relit le {} de l'objectif {id}…",
        crew.manager.model,
        spec.document,
        id = store.reference(id)
    );
    match dossier::review(
        crew.queue,
        &crew.forge.manager,
        store,
        spec,
        id,
        &crew.manager,
    )
    .await?
    {
        ReviewOutcome::ChangesRequested(text) => {
            println!(
                "Chef de projet : corrections demandées à {}.\n{text}",
                spec.author_name
            );
        }
        ReviewOutcome::Approved | ReviewOutcome::ForwardedToConductor => {
            println!(
                "Chef de projet : {}",
                dossier_waiting_line(store, spec, id)?
            );
        }
    }
    Ok(())
}

/// Ligne qui dit au chef d'orchestre comment décider d'un dossier.
fn dossier_waiting_line(
    store: &Store,
    spec: &orchestratix_agents::dossier::DossierSpec,
    id: TicketId,
) -> Result<String> {
    let d = store.dossier(spec.kind, id)?.ok_or_else(|| {
        format!(
            "aucun {} pour l'objectif {id}",
            spec.document,
            id = store.reference(id)
        )
    })?;
    let (n, cmd, subject) = (id.0, spec.command, spec.subject);
    Ok(match d.pull_request {
        Some(pr) => format!(
            "{subject} attend votre validation : fusionnez la PR n° {pr} de {} pour valider, ou fermez-la avec un commentaire (ou orchestratix {cmd} valider {n} / refuser {n} --motif \"…\").",
            d.repository
        ),
        None => format!(
            "{subject} ({}) attend votre validation : orchestratix {cmd} valider {n}, ou refuser {n} --motif \"…\".",
            spec.path
        ),
    })
}

/// `orchestratix architecture …` (et autres dossiers) : décisions du chef d'orchestre.
async fn dossier(
    forge: &ForgeArgs,
    store: &mut Store,
    spec: &orchestratix_agents::dossier::DossierSpec,
    cmd: DossierCommand,
) -> Result {
    use orchestratix_agents::dossier;
    match cmd {
        DossierCommand::Liste => {
            let all = store.dossiers(spec.kind)?;
            if all.is_empty() {
                println!("Aucun {}.", spec.document);
            }
            for d in all {
                let goal = store.ticket(d.objective)?;
                println!(
                    "{} {} — {} — {}{}",
                    goal.reference(),
                    goal.title,
                    d.repository,
                    d.status.label(),
                    d.pull_request
                        .map(|n| format!(" (PR n° {n})"))
                        .unwrap_or_default()
                );
            }
        }
        DossierCommand::Valider { objectif } => {
            // La fusion passe par le compte de l'intégrateur.
            let accounts = forge.accounts()?;
            // Numéro de l'objectif dans le projet (`--projet` ou projet en
            // cours), pas l'identifiant interne.
            let id = ticket_number(store, objectif)?;
            dossier::approve(&accounts.integrator, store, spec, id).await?;
            println!(
                "{} de l'objectif {id} validé : {}.",
                capitalized(spec.document),
                spec.next,
                id = store.reference(id)
            );
        }
        DossierCommand::Refuser { objectif, motif } => {
            let accounts = forge.accounts()?;
            // Numéro de l'objectif dans le projet (`--projet` ou projet en
            // cours), pas l'identifiant interne.
            let id = ticket_number(store, objectif)?;
            dossier::reject(
                accounts.dossier_author(spec.author),
                store,
                spec,
                id,
                &motif,
            )
            .await?;
            println!(
                "{} de l'objectif {id} refusé : {} le réécrit.",
                capitalized(spec.document),
                spec.author_name,
                id = store.reference(id)
            );
        }
    }
    Ok(())
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Cadrage d'un objectif. `quality` : la relecture SMART des exigences en
/// brouillon est faite avec le modèle du responsable qualité.
async fn frame<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
    quality: bool,
) -> Result<orchestratix_agents::framing::FramingOutcome> {
    use orchestratix_agents::framing::{self, FramingOutcome};
    // Le ticket Forgejo de l'objectif reçoit les questions : il doit exister.
    synchronize(&crew.forge.manager, store, &[], false).await;
    let config = if quality {
        eprintln!(
            "Le responsable qualité ({}) relit les exigences de l'objectif {id}…",
            crew.quality.model,
            id = store.reference(id)
        );
        &crew.quality
    } else {
        eprintln!(
            "Le chef de projet ({}) cadre l'objectif {id}…",
            crew.manager.model,
            id = store.reference(id)
        );
        &crew.manager
    };
    let out = framing::frame(crew.queue, &crew.forge.manager, store, id, config).await?;
    println!(
        "Chef de projet : objectif {id}, {out}.",
        id = store.reference(id)
    );
    match &out {
        FramingOutcome::Asked(questions) => {
            for q in questions {
                println!("  - {}", q.text);
            }
            println!("{ANSWER_HELP}");
        }
        FramingOutcome::Written(ids) | FramingOutcome::Rewritten(ids) => {
            for r in ids {
                let r = store.requirement(*r)?;
                println!(
                    "  {} [{}, {}] {}",
                    r.id,
                    r.version.as_deref().unwrap_or("?"),
                    r.capability,
                    r.statement,
                );
                for sc in &r.scenarios {
                    println!("      {sc}");
                }
            }
        }
        FramingOutcome::Checked { rejected, .. } => {
            for (r, reason) in rejected {
                println!("  {r} à reprendre : {reason}");
            }
        }
        FramingOutcome::Planned(tickets) => print_tickets(store, tickets)?,
        FramingOutcome::Waiting(_) | FramingOutcome::HandedToGameDesign => {}
    }
    if matches!(
        out,
        FramingOutcome::Checked { .. } | FramingOutcome::Planned(_)
    ) && let Some(repo) = store.ticket(id)?.repository
    {
        // Le cahier des charges publié suit chaque étape ; un échec
        // (branche protégée…) n'arrête pas l'équipe.
        if let Err(e) =
            orchestratix_agents::documents::publish(&crew.forge.manager, store, &repo).await
        {
            eprintln!("Documents de {repo} non publiés : {e}");
        }
    }
    synchronize(&crew.forge.manager, store, &[], false).await;
    Ok(out)
}

fn questions(store: &Store, all: bool) -> Result {
    let qs: Vec<_> = store
        .questions(None)?
        .into_iter()
        .filter(|q| all || q.answer.is_none())
        .collect();
    if qs.is_empty() {
        println!("Aucune question en attente.");
        return Ok(());
    }
    let mut current = None;
    for q in qs {
        if current != Some(q.ticket) {
            println!(
                "Objectif {} : {}",
                store.reference(q.ticket),
                store.ticket(q.ticket)?.title
            );
            current = Some(q.ticket);
        }
        println!(
            "  {} ({}) {}",
            q.reference(),
            q.asked_by.title().to_lowercase(),
            q.text
        );
        if let Some(a) = &q.answer {
            println!("      → {a}");
        }
    }
    if !all {
        println!("\n{ANSWER_HELP}");
    }
    Ok(())
}

/// Où répondre aux questions des agents.
const ANSWER_HELP: &str = "Chaque question est un ticket Forgejo qui vous est assigné (étiquette « question ») : \
répondez-y en commentaire, la réponse est transmise à l'agent à la prochaine synchronisation. \
L'équipe continue le reste en attendant.";

/// Chef testeur : plan de vérification d'un objectif.
async fn plan_verification<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result {
    eprintln!(
        "Le chef testeur ({}) écrit le plan de vérification de l'objectif {id}…",
        crew.test_team.model,
        id = store.reference(id)
    );
    let ids =
        orchestratix_agents::test_team::plan_verification(crew.queue, store, id, &crew.test_team)
            .await?;
    println!("Chef testeur : {} vérification(s).", ids.len());
    for v in ids {
        let v = store.verification(v)?;
        println!(
            "  {} ({}) {} — {}",
            v.id,
            v.method.letter(),
            v.title,
            v.requirements
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    publish_quietly(crew, store, id).await;
    Ok(())
}

/// Responsable qualité : relecture du plan de vérification d'un objectif.
async fn review_verifications<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result {
    eprintln!(
        "Le responsable qualité ({}) relit le plan de vérification de l'objectif {id}…",
        crew.quality.model,
        id = store.reference(id)
    );
    let (accepted, rejected) =
        orchestratix_agents::quality::review_verifications(crew.queue, store, id, &crew.quality)
            .await?;
    println!(
        "Responsable qualité : {} vérification(s) acceptée(s), {} écartée(s).",
        accepted.len(),
        rejected.len()
    );
    for (v, reason) in &rejected {
        println!("  {v} écartée : {reason}");
    }
    publish_quietly(crew, store, id).await;
    Ok(())
}

/// Responsable qualité : recherche de failles évidentes sur la branche
/// principale des dépôts. Renvoie faux en cas d'échec.
async fn security(forge: &ForgejoClient, store: &mut Store, extra: &[String]) -> bool {
    let Some(repos) = known_repositories(store, extra) else {
        return false;
    };
    let mut ok = true;
    for repo in repos {
        match orchestratix_agents::quality::security_scan(forge, store, &repo).await {
            Ok((findings, opened)) => {
                for f in &findings {
                    println!(
                        "Sécurité ({repo}) : {} ligne {} : {}.",
                        f.path, f.line, f.what
                    );
                }
                for id in &opened {
                    println!(
                        "Sécurité ({repo}) : anomalie {id} ouverte.",
                        id = store.reference(*id)
                    );
                }
            }
            Err(orchestratix_agents::quality::SecurityError::Forge(e)) if e.is_not_found() => {
                forget_missing_repository(&repo);
            }
            Err(e) => {
                eprintln!("Recherche de sécurité sur {repo} impossible : {e}");
                ok = false;
            }
        }
    }
    ok
}

/// Testeur : campagne de vérification d'un ticket global terminé.
async fn campaign<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &mut Store,
    id: TicketId,
) -> Result {
    eprintln!(
        "Le testeur ({}) vérifie les exigences du ticket global {id}…",
        crew.test_team.model,
        id = store.reference(id)
    );
    let r = orchestratix_agents::test_team::run_campaign(
        crew.queue,
        &crew.forge.manager,
        store,
        id,
        &crew.test_team,
    )
    .await?;
    println!(
        "Testeur : {} vérification(s) réussie(s), {} en échec sur {}.",
        r.passed.len(),
        r.failed.len(),
        &r.commit[..r.commit.len().min(8)]
    );
    for (v, reason) in &r.failed {
        println!("  {v} : {reason}");
    }
    for a in &r.anomalies {
        println!(
            "  Anomalie ouverte : {a} {}",
            store.ticket(*a)?.title,
            a = store.reference(*a)
        );
    }
    if r.waiting_ci {
        println!("  Tests en attente du verdict de la CI de la branche principale.");
    }
    if !r.demonstrations.is_empty() {
        println!(
            "  Démonstrations à jouer à la recette : {}",
            r.demonstrations
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    publish_quietly(crew, store, id).await;
    Ok(())
}

/// Republie les documents du dépôt d'un ticket ; un échec n'arrête pas
/// l'équipe.
async fn publish_quietly<E: orchestratix_core::Engine>(
    crew: &Crew<'_, E>,
    store: &Store,
    id: TicketId,
) {
    let Ok(Some(repo)) = store.ticket(id).map(|t| t.repository) else {
        return;
    };
    if let Err(e) = orchestratix_agents::documents::publish(&crew.forge.manager, store, &repo).await
    {
        eprintln!("Documents de {repo} non publiés : {e}");
    }
}

async fn publish_documents(store: &Store, depot: &str, forge: &ForgeArgs) -> Result {
    use orchestratix_agents::documents::{Published, publish};
    // Le cahier des charges est le document du chef de projet : il publie.
    let client = forge.agent_client(&forge.jeton_chef)?;
    match publish(&client, store, depot).await? {
        Published::Committed { paths, sha } => println!(
            "Documents publiés sur {depot} (commit {}) : {}",
            &sha[..sha.len().min(8)],
            paths.join(", ")
        ),
        Published::UpToDate => println!("Les documents de {depot} sont déjà à jour."),
    }
    Ok(())
}

fn gib(bytes: u64) -> String {
    format!("{:.1} Go", bytes as f64 / 1_073_741_824.0)
}

#[cfg(test)]
mod settings_tests {
    use super::{
        Store, TicketStatus, abandon_project_tickets, project_description, project_list,
        set_setting,
    };

    #[test]
    fn a_new_project_is_described_by_the_first_line_of_its_indications() {
        assert_eq!(
            project_description("\n  Un casse-briques  \nAvec des bonus"),
            "Un casse-briques"
        );
        assert_eq!(
            project_description(" "),
            "Projet de l'équipe d'agents Orchestratix"
        );
        let long = project_description(&"é".repeat(300));
        assert_eq!(long.chars().count(), 200);
        assert!(long.ends_with('…'));
    }

    #[test]
    fn project_list_marks_the_current_and_archived_projects() {
        let p = |name: &str, description: &str, archived| orchestratix_forgejo::Project {
            full_name: name.into(),
            description: description.into(),
            archived,
        };
        assert_eq!(
            project_list(
                &[
                    p("hugo/cb", "Casse-briques", false),
                    p("hugo/jeu", "", true),
                    p("hugo/x", "", false)
                ],
                Some("hugo/cb")
            ),
            "hugo/cb  (en cours) : Casse-briques\nhugo/jeu  (archivé)\nhugo/x\n"
        );
    }

    #[test]
    fn deleting_a_project_abandons_its_unfinished_tickets_only() {
        let mut store = Store::open_in_memory().unwrap();
        let mut new = |repo: &str| {
            store
                .create_ticket(orchestratix_store::NewTicket {
                    title: "Balle".into(),
                    repository: Some(repo.into()),
                    ..Default::default()
                })
                .unwrap()
                .id
        };
        let gone = new("hugo/jeu");
        let kept = new("hugo/cb");
        assert_eq!(abandon_project_tickets(&mut store, "hugo/jeu").unwrap(), 1);
        assert_eq!(
            store.ticket(gone).unwrap().status(),
            TicketStatus::Abandoned
        );
        assert_eq!(store.ticket(kept).unwrap().status(), TicketStatus::New);
        assert_eq!(abandon_project_tickets(&mut store, "hugo/jeu").unwrap(), 0);
    }

    #[test]
    fn current_repository_line_is_replaced_or_added() {
        let text =
            "# Réglages\nexport ORCHESTRATIX_DEPOT=hugo/jeu\nexport ORCHESTRATIX_DEPOT_X=1\n";
        assert_eq!(
            set_setting(text, "ORCHESTRATIX_DEPOT", "hugo/briques"),
            "# Réglages\nexport ORCHESTRATIX_DEPOT=hugo/briques\nexport ORCHESTRATIX_DEPOT_X=1\n"
        );
        assert_eq!(
            set_setting("", "ORCHESTRATIX_DEPOT", "hugo/b"),
            "export ORCHESTRATIX_DEPOT=hugo/b\n"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::Cli;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn ticket_numbers_are_read_in_the_project() {
        use orchestratix_store::{NewTicket, Store};
        let mut store = Store::open_in_memory().unwrap();
        for repo in ["hugo/jeu", "hugo/cb"] {
            store
                .create_ticket(NewTicket {
                    title: repo.into(),
                    repository: Some(repo.into()),
                    ..Default::default()
                })
                .unwrap();
        }
        let id = super::ticket_in(&store, "hugo/cb", 1).unwrap();
        assert_eq!(
            store.ticket(id).unwrap().repository.as_deref(),
            Some("hugo/cb")
        );
        let err = super::ticket_in(&store, "hugo/cb", 2).unwrap_err();
        assert_eq!(err.to_string(), "le projet hugo/cb n'a pas de ticket n° 2");
    }

    #[test]
    fn skills_report_lists_each_role() {
        use orchestratix_core::{Role, Skill, SkillOrigin, SkillSet};
        let mut set = SkillSet::builtin();
        set.insert(
            Skill::parse(
                "tdd.md",
                "---\ndescription: Faire passer les tests\nroles: developpeur\nmots: test\n---\nx",
                SkillOrigin::User,
            )
            .unwrap(),
        );
        set.set_disabled(Some(Role::Developer), "godot4-gdscript", true);
        let report = super::skills_report(&set, &[Role::Developer, Role::ReleaseManager]);
        assert!(
            report.contains("(de base, projet godot) [coupée]"),
            "{report}"
        );
        assert!(
            report.starts_with("Développeur (developpeur)\n"),
            "{report}"
        );
        assert!(report.contains("godot4-gdscript"), "{report}");
        assert!(report.contains("(de base, projet godot)"), "{report}");
        assert!(report.contains("(personnelle, mots : test)"), "{report}");
        assert!(report.contains("(de base, étapes : code)"), "{report}");
        assert!(
            report.ends_with("Responsable release (responsable-release)\n  (aucune)\n"),
            "{report}"
        );
    }
}
