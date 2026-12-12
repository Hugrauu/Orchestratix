# Orchestratix

Orchestratix est une application Linux de bureau qui fait travailler ensemble les agents IA locaux d'Hugo comme les employés d'une entreprise : chacun a un poste, un responsable, des tâches et un budget de ressources. Hugo en est le dirigeant : il fixe les objectifs, valide les décisions sensibles et suit l'activité.

Le premier usage visé est une équipe de développement logiciel agile et autonome : un chef de projet écrit le backlog, des développeurs ouvrent des pull requests, un relecteur relit, un testeur teste, le tout sur une forge Forgejo locale et avec des modèles servis par Ollama.

> Projet privé. Aucune licence n'est accordée.

## État actuel

Étape 1 de la feuille de route (socle), en cours. Ce qui existe :

- le modèle métier : postes, fiches d'agents, tickets et leur cycle de vie (Nouveau, Planifié, En cours, Bloqué, En revue, Terminé, Abandonné) ;
- l'interface commune des moteurs d'inférence et un adaptateur Ollama (réponse, liste des modèles installés et chargés, déchargement) ;
- la file d'attente GPU : un seul appel de modèle à la fois, ordonné par priorité, qui regroupe les appels sur le modèle déjà chargé et décharge l'ancien avant d'en charger un autre ;
- un squelette de service de fond `orchestratixd` qui démarre et s'arrête proprement ;
- une ligne de commande `orchestratix` : `postes`, `modeles`, `demander`.

## Organisation du code

```
Cargo.toml                    workspace Cargo
crates/
  orchestratix-core/          modèle métier et interface des moteurs, sans dépendance externe
  orchestratix-ollama/        adaptateur Ollama (API native)
  orchestratix-scheduler/     file d'attente GPU
  orchestratix-daemon/        binaire orchestratixd (service de fond)
  orchestratix-cli/           binaire orchestratix (ligne de commande)
```

Crates prévus aux étapes suivantes : adaptateur llama.cpp, client Forgejo, stockage SQLite, API locale, et interface egui avec la vue open space.

Choix de conception :

- **Sobriété** : la machine est dédiée aux modèles. Le service tourne sur un seul fil d'exécution et les binaires de production sont optimisés et allégés (`lto`, `strip`). Au repos, `orchestratixd` occupe environ 3 Mo de RAM.
- **Cœur indépendant** : `orchestratix-core` ne connaît ni Ollama, ni Forgejo, ni l'interface. Tout le reste s'appuie sur lui.
- **Identifiants en anglais, textes en français** : le code suit les conventions Rust, les messages et la documentation sont en français.

## Prérequis

- Ubuntu 26.04 (seule cible visée).
- Rust stable via [rustup](https://rustup.rs) ; la version est fixée par `rust-toolchain.toml` (version minimale : 1.88, édition 2024).
- [Ollama](https://ollama.com) en local, avec au moins un modèle (par exemple `ollama pull qwen2.5-coder:7b`). Forgejo viendra plus tard.

```sh
sudo apt install build-essential
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

## Compiler et lancer

```sh
cargo build --release
./target/release/orchestratix postes
./target/release/orchestratix modeles
./target/release/orchestratix demander -m qwen2.5-coder:7b -s "Tu es développeur Godot." "Écris un script GDScript qui fait clignoter un Label."
./target/release/orchestratixd          # Ctrl+C pour arrêter
```

L'adresse d'Ollama se règle avec `--ollama` ou `ORCHESTRATIX_OLLAMA_URL` (par défaut `http://127.0.0.1:11434`). Le niveau de journal se règle avec `ORCHESTRATIX_LOG` (par exemple `ORCHESTRATIX_LOG=debug`).

### Ollama et la VRAM

Orchestratix utilise l'API native d'Ollama, qui seule permet de décharger un modèle. La file d'attente GPU décharge le modèle précédent avant d'en appeler un autre, et un modèle inutilisé est libéré au bout de 10 minutes. Pour qu'Ollama lui-même ne garde jamais deux modèles en mémoire, on peut aussi régler `OLLAMA_MAX_LOADED_MODELS=1` dans son service.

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
