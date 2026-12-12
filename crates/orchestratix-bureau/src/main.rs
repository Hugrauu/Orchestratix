//! `orchestratix-bureau` : l'interface graphique d'Orchestratix.
//!
//! Une fenêtre egui qui lit l'état de l'entreprise dans la base (via
//! `orchestratix-view`) et passe toutes ses actions au programme
//! `orchestratix`. Elle ne redessine qu'une fois par seconde, et plus du tout
//! quand elle est cachée : la machine reste aux modèles.

mod app;
mod command;
mod office;
mod style;

use std::path::PathBuf;
use std::process::ExitCode;

const HELP: &str = "\
orchestratix-bureau : l'open space d'Orchestratix

Options :
  --base FICHIER        base de données (sinon ORCHESTRATIX_DB, ou
                        ~/.local/share/orchestratix/orchestratix.db)
  --rendu-cpu           dessine sur le processeur (Mesa llvmpipe) : aucune
                        mémoire vidéo prise aux modèles
  --orchestratix CHEMIN programme orchestratix à utiliser pour les commandes
  --aide                cette aide";

/// Variable posée quand le programme se relance pour le rendu sur le
/// processeur (évite de boucler).
const CPU_MARK: &str = "ORCHESTRATIX_RENDU_CPU";

struct Args {
    base: Option<PathBuf>,
    cpu: bool,
    program: Option<PathBuf>,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        base: std::env::var_os("ORCHESTRATIX_DB").map(PathBuf::from),
        cpu: false,
        program: None,
    };
    let mut it = std::env::args_os().skip(1);
    while let Some(a) = it.next() {
        match a.to_str() {
            Some("--base") => args.base = Some(it.next().ok_or("--base sans fichier")?.into()),
            Some("--rendu-cpu") => args.cpu = true,
            Some("--orchestratix") => {
                args.program = Some(it.next().ok_or("--orchestratix sans chemin")?.into());
            }
            Some("--aide" | "--help" | "-h") => return Ok(None),
            _ => return Err(format!("option inconnue : {}", a.to_string_lossy())),
        }
    }
    Ok(Some(args))
}

/// Le programme `orchestratix` installé à côté de celui-ci, sinon celui du
/// PATH.
fn default_program() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("orchestratix")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "orchestratix".into())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(a)) => a,
        Ok(None) => {
            println!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("erreur : {e}\n\n{HELP}");
            return ExitCode::FAILURE;
        }
    };
    // Rendu sur le processeur : Mesa le fait si ces variables sont posées
    // avant le démarrage ; on se relance donc avec elles.
    if args.cpu && std::env::var_os(CPU_MARK).is_none() {
        let status = std::env::current_exe().and_then(|exe| {
            std::process::Command::new(exe)
                .args(std::env::args_os().skip(1))
                .env(CPU_MARK, "1")
                .env("LIBGL_ALWAYS_SOFTWARE", "1")
                .env("GALLIUM_DRIVER", "llvmpipe")
                .status()
        });
        return match status {
            Ok(s) if s.success() => ExitCode::SUCCESS,
            Ok(_) => ExitCode::FAILURE,
            Err(e) => {
                eprintln!("erreur : relance pour le rendu CPU impossible : {e}");
                ExitCode::FAILURE
            }
        };
    }
    let Some(base) = args.base.clone().or_else(orchestratix_store::default_path) else {
        eprintln!("erreur : impossible de trouver la base : utilisez --base");
        return ExitCode::FAILURE;
    };
    if let Some(dir) = base.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        eprintln!("erreur : {}: {e}", dir.display());
        return ExitCode::FAILURE;
    }
    let store = match orchestratix_store::Store::open(&base) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("erreur : {}: {e}", base.display());
            return ExitCode::FAILURE;
        }
    };
    let settings = command::settings_file()
        .and_then(|f| std::fs::read_to_string(f).ok())
        .map(|text| command::read_settings(&text))
        .unwrap_or_default();
    let launcher = command::Launcher::new(args.program.unwrap_or_else(default_program), args.base)
        .with_settings(settings);
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_title("Orchestratix")
            .with_app_id("orchestratix-bureau")
            .with_inner_size([1280.0, 800.0])
            .with_min_inner_size([960.0, 600.0]),
        ..Default::default()
    };
    let cpu = std::env::var_os(CPU_MARK).is_some();
    let result = eframe::run_native(
        "Orchestratix",
        options,
        Box::new(move |cc| Ok(Box::new(app::App::new(cc, store, base, launcher, cpu)))),
    );
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("erreur : fenêtre impossible : {e}");
            if !cpu {
                eprintln!("Essayez orchestratix-bureau --rendu-cpu.");
            }
            ExitCode::FAILURE
        }
    }
}
