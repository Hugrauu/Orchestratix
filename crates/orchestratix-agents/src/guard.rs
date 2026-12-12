//! Garde-fous appliqués aux propositions des modèles avant d'agir.

/// Vérifie qu'un chemin proposé par un modèle reste dans le dépôt et ne
/// touche pas aux fichiers sensibles. Renvoie la raison du refus.
pub fn check_path(path: &str) -> Result<(), String> {
    if path.is_empty() {
        return Err("chemin vide".into());
    }
    if path.len() > 200 {
        return Err(format!("chemin trop long : {path}"));
    }
    if path.starts_with('/') || path.contains('\\') {
        return Err(format!("chemin absolu ou invalide : {path}"));
    }
    let allowed = |c: char| c.is_alphanumeric() || "._-/ ".contains(c);
    if !path.chars().all(allowed) {
        return Err(format!("caractère non autorisé dans {path}"));
    }
    for part in path.split('/') {
        if part.is_empty() || part == "." || part == ".." {
            return Err(format!("chemin invalide : {path}"));
        }
    }
    let first = path.split('/').next().unwrap_or_default();
    if matches!(first, ".git" | ".forgejo" | ".gitea" | ".github") {
        return Err(format!("dossier protégé : {path}"));
    }
    let name = path.rsplit('/').next().unwrap_or_default();
    if name == ".env" || name.starts_with(".env.") {
        return Err(format!("fichier de secrets protégé : {path}"));
    }
    Ok(())
}

/// Vrai si le fichier est probablement du texte utile à montrer au modèle.
pub fn is_probably_text(path: &str) -> bool {
    const BINARY: &[&str] = &[
        "png", "jpg", "jpeg", "gif", "webp", "svg", "ico", "bmp", "tga", "ogg", "wav", "mp3",
        "ttf", "otf", "woff", "woff2", "zip", "gz", "pck", "res", "scn", "import", "exe", "so",
        "dll", "bin", "pdf", "glb", "gltf", "blend", "fbx", "obj",
    ];
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    !matches!(ext, Some(e) if BINARY.contains(&e.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_normal_paths() {
        for p in [
            "main.gd",
            "scenes/joueur.tscn",
            "docs/Mon fichier.md",
            ".gitignore",
        ] {
            assert_eq!(check_path(p), Ok(()), "{p}");
        }
    }

    #[test]
    fn rejects_escapes_and_sensitive_files() {
        for p in [
            "",
            "/etc/passwd",
            "../x",
            "a/../../x",
            "a//b",
            "./a",
            ".git/config",
            ".forgejo/workflows/ci.yml",
            "config/.env",
            ".env.local",
            "a\\b",
            "a?b",
        ] {
            assert!(check_path(p).is_err(), "{p}");
        }
    }

    #[test]
    fn detects_binary_assets() {
        assert!(is_probably_text("player.gd"));
        assert!(is_probably_text("project.godot"));
        assert!(is_probably_text("Makefile"));
        assert!(!is_probably_text("icon.PNG"));
        assert!(!is_probably_text("icon.svg.import"));
    }
}
