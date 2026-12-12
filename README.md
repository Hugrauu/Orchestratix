# Orchestratix

Orchestratix est une application Linux de bureau qui fait travailler ensemble les agents IA locaux d'Hugo comme les employés d'une entreprise : chacun a un poste, un responsable, des tâches et un budget de ressources. Hugo en est le dirigeant : il fixe les objectifs, valide les décisions sensibles et suit l'activité.

Le premier usage visé est une équipe de développement logiciel agile et autonome : un chef de projet écrit le backlog, des développeurs ouvrent des pull requests, un relecteur relit, un testeur teste, le tout sur une forge Forgejo locale et avec des modèles servis par Ollama.

> Projet privé. Aucune licence n'est accordée.

## État actuel

Étape 1 de la feuille de route (socle), en cours. Ce qui existe :

- le modèle métier : postes, fiches d'agents, tickets et leur cycle de vie (Nouveau, Planifié, En cours, Bloqué, En revue, Terminé, Abandonné) ;
- un squelette de service de fond `orchestratixd` qui démarre et s'arrête proprement ;
- une ligne de commande `orchestratix` (pour l'instant : `orchestratix postes`).

## Organisation du code

```
Cargo.toml                    workspace Cargo
crates/
  orchestratix-core/          modèle métier, sans dépendance externe
  orchestratix-daemon/        binaire orchestratixd (service de fond)
  orchestratix-cli/           binaire orchestratix (ligne de commande)
```

Crates prévus aux étapes suivantes : adaptateur Ollama (puis llama.cpp), client Forgejo, planificateur GPU, stockage SQLite, API locale, et interface egui avec la vue open space.

Choix de conception :

- **Sobriété** : la machine est dédiée aux modèles. Le service tourne sur un seul fil d'exécution et les binaires de production sont optimisés et allégés (`lto`, `strip`). Au repos, `orchestratixd` occupe environ 3 Mo de RAM.
- **Cœur indépendant** : `orchestratix-core` ne connaît ni Ollama, ni Forgejo, ni l'interface. Tout le reste s'appuie sur lui.
- **Identifiants en anglais, textes en français** : le code suit les conventions Rust, les messages et la documentation sont en français.

## Prérequis

- Ubuntu 26.04 (seule cible visée).
- Rust stable via [rustup](https://rustup.rs) ; la version est fixée par `rust-toolchain.toml` (version minimale : 1.85, édition 2024).
- Plus tard : Ollama et Forgejo en local.

```sh
sudo apt install build-essential
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

## Compiler et lancer

```sh
cargo build --release
./target/release/orchestratix postes
./target/release/orchestratixd          # Ctrl+C pour arrêter
```

Le niveau de journal se règle avec `ORCHESTRATIX_LOG` (par exemple `ORCHESTRATIX_LOG=debug`).

## Vérifier avant une PR

Les mêmes commandes que la CI :

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## Documents de référence

- Cahier des charges (v0.5) : https://claude.ai/artifact/Q2jHMPgjooDRWzvT5FtVBA
- Comparatif des outils existants : https://claude.ai/artifact/LP7i1WEyXBqwf5DbpD9LQw
