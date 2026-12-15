//! Mise en place des tests Godot (GUT) dans un dépôt de la forge.

use orchestratix_forgejo::{Commit, FileChange, ForgejoClient, ForgejoError, PullRequest, RepoRef};

/// Modèle du workflow Forgejo Actions qui lance GUT sur chaque pull
/// request ; les versions sont celles de [`GodotSetup`].
const WORKFLOW_TEMPLATE: &str = include_str!("../templates/tests-godot.yml");
/// Chemin du workflow dans le dépôt.
pub const WORKFLOW_PATH: &str = ".forgejo/workflows/tests-godot.yml";
/// Test d'exemple, pour que le dossier des tests existe.
pub const EXAMPLE_TEST: &str = include_str!("../templates/test_projet.gd");
/// Chemin du test d'exemple.
pub const EXAMPLE_TEST_PATH: &str = "test/test_projet.gd";
/// Dossier des tests GUT.
pub const TEST_DIR: &str = "test/";
/// Marqueur des commentaires d'échec publiés par le workflow.
pub const CI_COMMENT_MARKER: &str = "<!-- orchestratix-ci sha=";

/// Branche utilisée pour proposer la mise en place.
const BRANCH: &str = "orchestratix/preparer-tests";

/// Versions de Godot et de GUT des projets, et durée maximale de leurs
/// tests en CI (section `[godot]` et `[ci]` de `config.toml`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GodotSetup {
    /// Version de Godot, par exemple « 4.7.2 ».
    pub godot: String,
    /// Version de GUT, sans « v », par exemple « 9.7.1 ».
    pub gut: String,
    /// Durée maximale d'une exécution des tests, en minutes.
    pub run_minutes: u64,
}

impl GodotSetup {
    /// Le workflow de tests pour ces versions.
    pub fn workflow(&self) -> String {
        WORKFLOW_TEMPLATE
            .replace("@GODOT_VERSION@", &self.godot)
            .replace("@GUT_VERSION@", self.gut.trim_start_matches('v'))
            .replace("@DUREE_MAX_MINUTES@", &self.run_minutes.max(1).to_string())
    }

    /// Version courte pour `project.godot` (« 4.7 »).
    pub fn feature(&self) -> String {
        self.godot.split('.').take(2).collect::<Vec<_>>().join(".")
    }
}

/// Résultat de [`prepare_repository`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prepared {
    /// Pull request de mise en place ouverte.
    Opened(PullRequest),
    /// Le workflow est déjà sur la branche principale.
    AlreadyPresent,
    /// Une mise en place attend déjà d'être fusionnée (branche existante).
    Pending(String),
}

/// Fichiers de départ d'un dépôt neuf : un projet Godot 4 vide, le workflow
/// de tests et un test d'exemple, à écrire directement sur la branche
/// principale.
pub fn starter_files(project: &str, setup: &GodotSetup) -> Vec<FileChange> {
    let name = project.replace('"', "");
    let feature = setup.feature();
    vec![
        FileChange::Create {
            path: "project.godot".into(),
            content: format!(
                "; Projet Godot créé par Orchestratix.\nconfig_version=5\n\n[application]\n\n\
config/name=\"{name}\"\nconfig/features=PackedStringArray(\"{feature}\")\n"
            ),
        },
        FileChange::Create {
            path: WORKFLOW_PATH.into(),
            content: setup.workflow(),
        },
        FileChange::Create {
            path: EXAMPLE_TEST_PATH.into(),
            content: EXAMPLE_TEST.into(),
        },
    ]
}

/// Propose, par une pull request, le workflow de tests et un test d'exemple.
pub async fn prepare_repository(
    forge: &ForgejoClient,
    repo: &RepoRef,
    setup: &GodotSetup,
) -> Result<Prepared, ForgejoError> {
    let info = forge.repository(repo).await?;
    let tree = forge.tree(repo, &info.default_branch).await?;
    if tree.iter().any(|f| f.path == WORKFLOW_PATH) {
        return Ok(Prepared::AlreadyPresent);
    }
    if forge.branch_exists(repo, BRANCH).await? {
        return Ok(Prepared::Pending(BRANCH.into()));
    }
    let mut changes = vec![FileChange::Create {
        path: WORKFLOW_PATH.into(),
        content: setup.workflow(),
    }];
    if !tree.iter().any(|f| f.path.starts_with(TEST_DIR)) {
        changes.push(FileChange::Create {
            path: EXAMPLE_TEST_PATH.into(),
            content: EXAMPLE_TEST.into(),
        });
    }
    forge
        .commit(
            repo,
            &Commit {
                branch: info.default_branch.clone(),
                new_branch: Some(BRANCH.into()),
                message: "Mise en place des tests Godot (GUT) en CI".into(),
                changes,
            },
        )
        .await?;
    let pr = forge
        .create_pull_request(
            repo,
            "Mise en place des tests Godot (GUT) en CI",
            "Ajoute un workflow Forgejo Actions qui lance Godot sans écran et les tests GUT \
du dossier `test/` sur chaque pull request. L'agent testeur d'Orchestratix s'appuie dessus.\n\n\
Il faut un exécuteur Forgejo Actions (forgejo-runner) avec l'étiquette `docker`.",
            BRANCH,
            &info.default_branch,
        )
        .await?;
    Ok(Prepared::Opened(pr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_workflow_takes_the_chosen_versions() {
        let setup = GodotSetup {
            godot: "4.8.1".into(),
            gut: "v9.8.0".into(),
            run_minutes: 20,
        };
        let workflow = setup.workflow();
        assert!(workflow.contains("GODOT_VERSION: \"4.8.1\""));
        assert!(workflow.contains("GUT_VERSION: \"v9.8.0\""));
        assert!(workflow.contains("timeout-minutes: 20"));
        assert!(
            !workflow.contains("@GODOT")
                && !workflow.contains("@GUT")
                && !workflow.contains("@DUREE")
        );
        assert_eq!(setup.feature(), "4.8");
        let FileChange::Create { content, .. } = &starter_files("Jeu \"x\"", &setup)[0] else {
            panic!("project.godot attendu");
        };
        assert!(content.contains("config/name=\"Jeu x\""));
        assert!(content.contains("PackedStringArray(\"4.8\")"));
    }
}
