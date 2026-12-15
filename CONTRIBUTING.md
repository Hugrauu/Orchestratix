# Contribuer à Orchestratix

Merci de votre intérêt ! Ce guide résume comment le projet est construit et ce qu'on attend d'une pull request.

## Avant de commencer

- Pour un bogue ou une idée, ouvrez d'abord un ticket (issue) qui décrit le problème ou le besoin. Pour un changement important, attendez un premier avis avant d'écrire beaucoup de code.
- Le projet vise Ubuntu 26.04 et des modèles 100 % locaux. Une contribution ne doit pas faire dépendre Orchestratix d'un service dans le cloud.
- La documentation, les messages de l'application, les prompts des agents et les messages de commit sont **en français**.

## Préparer son poste

```sh
git clone https://github.com/Hugrauu/Orchestratix ~/Orchestratix
cd ~/Orchestratix
cargo build --workspace
```

La version de Rust est fixée par `rust-toolchain.toml` (canal stable avec `rustfmt` et `clippy`, Rust 1.89 au moins). Pour développer, il n'est pas nécessaire d'installer Ollama ni Forgejo : les tests les remplacent par des faux (voir plus bas). Pour essayer l'application en vrai, `./installer.sh` installe tout.

## Flux de travail

1. **Une branche par changement**, partie de `main`, et une pull request vers `main`.
2. **Tests d'abord (TDD)** : écrivez le test qui montre le bogue ou décrit le comportement voulu, vérifiez qu'il échoue, puis écrivez le code qui le fait passer.
3. **Petits incréments** : une PR = un sujet. Mieux vaut plusieurs petites PR faciles à relire qu'une grosse.
4. **La CI doit être verte** (format, lint, tests, vérification de `installer.sh`) et la PR relue avant d'être fusionnée.
5. **Nettoyez en passant** : quand une solution est repensée, supprimez le code, les options et la documentation devenus inutiles au lieu de les laisser dormir.

## Vérifications avant une PR

Les mêmes que la CI ([`.github/workflows/ci.yml`](.github/workflows/ci.yml)) :

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
bash -n installer.sh && shellcheck installer.sh
```

## Conventions de code

- **Identifiants en anglais** (types, fonctions, variables), **textes et documentation en français** (commentaires, messages, prompts, sous-commandes de la CLI).
- `unsafe` est interdit dans tout l'espace de travail (`unsafe_code = "forbid"`).
- Orchestratix reste **sobre** : la machine est dédiée aux modèles. Pas de dépendance lourde sans bonne raison, un seul fil d'exécution pour le service, page web sans JavaScript.
- **Orchestratix n'exécute jamais le code écrit par les agents** : les tests des projets tournent dans la CI de Forgejo, dans des conteneurs.
- Chaque crate a un rôle précis (voir « Pour développer » dans le [README](README.md)) ; `orchestratix-core` ne dépend d'aucune bibliothèque externe.
- Un changement du schéma SQLite ajoute une nouvelle étape de migration dans `orchestratix-store` (version suivante de `PRAGMA user_version`) ; on ne modifie jamais une étape déjà publiée.

## Tests

- Les appels à Ollama et à l'API Forgejo sont simulés avec [`wiremock`](https://crates.io/crates/wiremock) ; le module `testing` d'`orchestratix-agents` fournit un moteur de modèle scénarisé pour décrire les réponses des agents.
- Un test ne doit dépendre ni du réseau, ni d'un service installé sur la machine, ni de l'ordre des autres tests.
- Nommez les tests par le comportement attendu, en anglais : `blocked_ticket_is_taken_back`, par exemple.

## Installation automatisée

Toute l'installation doit rester **100 % automatisée** dans `installer.sh`, pour qu'une nouvelle machine se prépare sans rien faire à la main. Si une contribution demande un nouveau paquet, service ou réglage, ajoutez-le au script (relançable sans risque : il saute ce qui est déjà fait et garde les réglages). Ce que le script ne peut vraiment pas faire est listé à sa fin.

## Compétences des agents

Les compétences de base sont de courts fichiers Markdown dans [`skills/`](skills/), avec un en-tête (`nom`, `description`, `roles`, et facultativement `projet`, `mots`, `etapes`). Une nouvelle compétence doit rester courte et concrète : elle est ajoutée au prompt du modèle local, dont le contexte est limité.

## Accord de contribution

Orchestratix appartient à son auteur, Hugrauu, et il est distribué sous la licence [AGPL v3](LICENSE). Pour que l'auteur reste seul maître du projet, y compris pour en changer la licence plus tard, chaque contribution est acceptée aux conditions suivantes. En ouvrant une pull request, vous déclarez les accepter pour tout ce que vous y proposez :

1. **Droits.** Vous êtes l'auteur de votre contribution, ou vous avez le droit de la proposer (votre employeur l'autorise si elle a été écrite dans le cadre de votre travail). Elle ne contient pas de code tiers sous une licence incompatible avec l'AGPL v3.
2. **Licence accordée à l'auteur.** Vous accordez à Hugrauu, pour toute la durée des droits d'auteur et dans le monde entier, une licence gratuite, irrévocable et non exclusive pour reproduire, modifier, adapter, publier, distribuer et sous-licencier votre contribution, sous n'importe quelle licence, y compris une licence autre que l'AGPL v3 ou une licence non libre.
3. **Brevets.** Si votre contribution est couverte par un brevet que vous détenez, vous accordez à Hugrauu et aux utilisateurs d'Orchestratix une licence gratuite et irrévocable sur ce brevet, pour l'utiliser avec Orchestratix.
4. **Ce que vous gardez.** Vous restez auteur de votre contribution : vous pouvez la réutiliser comme vous le voulez ailleurs. Votre nom reste dans l'historique Git.
5. **Sans garantie.** Votre contribution est fournie « en l'état », sans garantie.

Si vous ne pouvez pas accepter ces conditions, ouvrez plutôt un ticket qui décrit le changement souhaité.

## Sécurité

Ne publiez jamais de jeton, de mot de passe, de clé WireGuard ni d'adresse de votre réseau dans un ticket, une PR ou un commit. Pour signaler une faille, contactez le mainteneur en privé (par un avis de sécurité GitHub) plutôt que dans un ticket public.
