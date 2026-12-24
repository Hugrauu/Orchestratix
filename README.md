# Orchestratix

Orchestratix fait travailler vos agents IA locaux comme les employés d'une entreprise de développement logiciel. Vous êtes le chef d'orchestre : vous donnez un objectif, répondez aux questions du chef de projet, validez le cahier des charges et faites la recette. L'équipe d'agents fait le reste, seule : tickets, tests d'abord (TDD), code, relecture, intégration continue et livraison, sur une forge Forgejo locale, avec des modèles servis par Ollama. Rien ne part dans le cloud, sauf les recherches web en lecture seule des agents (voir plus bas).

**Terrain de jeu : les jeux Godot.** Pour éprouver Orchestratix, l'équipe d'agents développe de petits jeux vidéo avec [Godot 4](https://godotengine.org/) en GDScript (un casse-briques, par exemple). Tout est prêt pour ce cas : l'installation crée un dépôt de jeu Godot avec ses tests GUT en CI, les agents ont des compétences dédiées à Godot, et un game designer écrit le document de game design avant les exigences. Rien n'empêche de viser d'autres projets, mais c'est sur les jeux Godot qu'Orchestratix est testé.

## Démarrage rapide

### Ce qu'il faut

- **Ubuntu 26.04** (d'autres versions récentes d'Ubuntu peuvent marcher, sans garantie) et un compte avec `sudo` ;
- **de la mémoire vive et une carte graphique** à la mesure du modèle choisi (voir « Le modèle ») ;
- **environ 50 Go libres** sur le disque (modèle, Docker, Rust, Godot) ;
- une connexion Internet pendant l'installation.

### 1. Récupérer Orchestratix

```sh
git clone https://github.com/Hugrauu/Orchestratix ~/Orchestratix
cd ~/Orchestratix
```

### 2. Tout installer

```sh
./installer.sh
```

Lancez-le avec votre compte, **sans** `sudo` : il demandera votre mot de passe quand il en a besoin. Le plus long est le téléchargement du modèle (24 Go). Le script peut être relancé à tout moment sans rien casser.

### 3. Faire ce que le script ne peut pas faire

À la fin, le script affiche une courte liste d'étapes à faire à la main. La plus courante : **se déconnecter puis se reconnecter** à votre session, pour utiliser Docker sans `sudo`.

### 4. Ouvrir Forgejo

Ouvrez http://127.0.0.1:3000 et connectez-vous avec votre nom d'utilisateur Linux. Le mot de passe est dans `~/.config/orchestratix/forgejo-mots-de-passe`. C'est là que vous suivrez les tickets, répondrez aux questions des agents et validerez leurs pull requests.

### 5. Lancer un premier projet

```sh
orchestratix depot creer casse-briques --objectif "Un casse-briques avec 3 vies et un score"
orchestratix equipe
```

Le chef de projet commence par vous poser ses questions : elles arrivent comme des tickets Forgejo avec l'étiquette `question`, qui vous sont assignés. Répondez-y en commentaire, l'équipe enchaîne seule. Pour suivre l'équipe, ouvrez **Orchestratix** dans le menu des applications (l'open space vu de dessus).

C'est tout. La suite de ce document détaille l'installation, le travail au quotidien et l'accès depuis le téléphone.

## Installation en détail

`installer.sh` fait toute l'installation, et peut être relancé à tout moment sans rien casser : il saute ce qui est déjà fait et garde les réglages (`~/.config/orchestratix/config.toml`, les lignes ajoutées à la main dans `~/.config/orchestratix/env` et le dépôt courant).

1. **Paquets** : outils de compilation, git, Docker et `docker compose` (vous êtes ajouté au groupe `docker`), bibliothèques OpenGL pour la fenêtre.
2. **Orchestratix** : Rust (rustup) si besoin, puis compilation et installation dans `~/.local/bin` de la commande `orchestratix`, du service `orchestratixd` et de la fenêtre `orchestratix-bureau`, avec son entrée « Orchestratix » dans le menu des applications.
3. **Godot** (version officielle, `godot.version` des réglages, la même que la CI des agents) avec la commande `godot` : pour le banc d'essai des modèles et pour lancer le jeu.
4. **Ollama** : installé ou mis à jour (0.30 au moins), réglé pour ne garder qu'un modèle en mémoire, puis téléchargement du modèle des agents (`modeles.defaut` des réglages, souvent 15 à 25 Go).
5. **Forgejo** : la forge (version 15 LTS) et son exécuteur de CI, dans Docker, sur la machine seulement (http://127.0.0.1:3000 par défaut, `forgejo.url`) ; votre compte administrateur et un compte par agent, chacun avec son jeton ; un dépôt de jeu privé (projet Godot 4 vide et tests GUT en CI) prêt pour l'équipe.
6. **Recherche web** : SearXNG, un métamoteur, dans Docker, sur la machine seulement (http://127.0.0.1:8888 par défaut, `recherche_web.url`), pour que les agents se documentent (voir « Recherche web des agents »).
7. **Réglages** : `~/.config/orchestratix/config.toml` (modèles, adresses, versions, limites : voir « Réglages » plus bas) et `~/.config/orchestratix/env` (jetons et dépôt courant, lisible par vous seul), chargé par `~/.bashrc` et lu par la fenêtre et le service.
8. **Service** : `orchestratixd`, service systemd de l'utilisateur, démarré avec la machine même sans session ouverte ; il sert la page web de pilotage.
9. **VPN du téléphone** (facultatif, avec `--hote`, retenu pour les fois suivantes) : WireGuard entre le PC et le téléphone, et deux QR codes à scanner.

### Piloter depuis le téléphone (facultatif)

```sh
./installer.sh --hote ADRESSE_PUBLIQUE_DE_LA_BOX
```

`ADRESSE_PUBLIQUE_DE_LA_BOX` est l'adresse IPv4 fixe de votre box internet, ou le nom de domaine qu'elle fournit (chez Free, par exemple, un nom en `xxx.freeboxos.fr`). Le script affiche ensuite, en plus :

- scanner les QR codes avec l'application WireGuard du téléphone ;
- rediriger le port UDP 51820 de la box vers le PC et lui donner un bail DHCP statique (dans l'interface d'administration de votre box).

Options utiles (`./installer.sh --aide`) : `--modele NOM`, `--depot NOM`, `--sans-modele`, `--sans-interface`, `--sans-forgejo`, `--sans-ollama`, `--sans-godot`, `--sans-recherche-web` (retenu jusqu'à `--recherche-web`).

Pour la mise à jour courante, le bouton « Mettre à jour » de la page web suffit (git pull, recompilation, redémarrage du service, sans sudo). Relancez `./installer.sh` quand une mise à jour touche aux paquets, à Ollama ou à Forgejo.

### Changer de machine

Sur l'ancienne machine :

```sh
deploy/sauvegarde/sauvegarder.sh --dossier /media/cle-usb
```

L'archive contient la base d'Orchestratix, Forgejo en entier (dépôts, tickets, pull requests, comptes, jetons), la configuration de l'exécuteur de CI, `~/.config/orchestratix` et le VPN du PC. Elle contient des secrets : gardez-la sur un support à vous. Les modèles d'Ollama n'y sont pas, ils sont retéléchargés.

Sur la nouvelle :

```sh
git clone https://github.com/Hugrauu/Orchestratix ~/Orchestratix
cd ~/Orchestratix
./installer.sh --restaurer /media/cle-usb/orchestratix-sauvegarde-AAAAMMJJ-HHMM.tar.gz
```

Tout revient à l'identique : mêmes comptes, mêmes jetons, mêmes dépôts, même historique, et le téléphone se reconnecte sans rien rescanner. Il ne reste qu'à rediriger le port de la box vers la nouvelle adresse locale du PC. Si Orchestratix a déjà des données sur la nouvelle machine, la restauration refuse de les remplacer, sauf avec `--ecraser` (les anciens réglages et l'ancienne base sont alors mis de côté).

### Recherche web des agents

Tous les postes peuvent se documenter sur le web pendant leur travail, avec deux outils en lecture seule : `recherche_web` (par le SearXNG local) et `lire_page` (texte d'une page publique ; les adresses locales et privées, Forgejo ou la box par exemple, sont refusées). Rien n'est publié et aucun code ne sort : seules les requêtes de recherche et les adresses lues partent sur Internet. Chaque recherche et chaque page lue est notée dans le journal du ticket (« Web (Poste) : … »).

```sh
orchestratix outils                                         # outils de chaque poste
orchestratix outils --poste developpeur --desactiver lire_page
orchestratix outils --poste tous --activer recherche_web
orchestratix outils --essai "casse-briques game design"     # recherche d'essai
```

Les outils coupés sont dans `~/.config/orchestratix/outils-desactives.txt`, relu à chaque appel : une équipe lancée suit le changement. `orchestratix config modifier recherche_web.active non` coupe tout.

## Au quotidien

Trois façons de piloter l'équipe, qui font exactement la même chose (elles lancent toutes la commande `orchestratix`) :

- **La fenêtre** (menu › Orchestratix) : l'open space vu de dessus, chaque agent à son bureau, la salle GPU, la file d'attente à la machine à café, l'état de la machine et de la CI, et une ligne de commande. Clic droit sur l'icône › « Ouvrir en rendu CPU » pour ne prendre aucune mémoire vidéo aux modèles.
- **La page web**, depuis le téléphone à travers le VPN : Forgejo en entier (liens « dans Forgejo », même jeton, aucun autre port ouvert), voir le projet en cours, en changer, créer, archiver ou supprimer un projet (onglet Projets), lancer ou arrêter l'équipe, voir les questions des agents (lien vers leur ticket Forgejo), créer un objectif ou un ticket, suivre tickets, métriques, journal et CI, mettre à jour Orchestratix. Elle n'est jamais exposée sur Internet. `deploy/acces-distant/desactiver-vpn.sh` coupe tout accès extérieur, `activer-vpn.sh` le rallume.
- **Le terminal** : `orchestratix --help` liste les commandes.

Un projet, c'est un dépôt Forgejo avec son propre suivi de tickets. L'équipe ne travaille que sur le projet en cours : en changer (`orchestratix depot choisir proprietaire/nom`, la page web ou la fenêtre) est pris en compte à l'action suivante, sans relancer l'équipe ; les autres projets attendent, rien n'est perdu. Retirer un projet l'archive (lecture seule, `depot restaurer` le rouvre) ; `depot supprimer NOM --confirmer NOM` l'efface pour de bon.

Le cycle d'un projet :

```sh
orchestratix depot creer casse-briques --objectif "Un casse-briques avec 3 vies et un score"
orchestratix equipe
```

1. **Cadrage** : le chef de projet vous pose ses questions (20 au plus par objectif, réglable avec `orchestratix config modifier equipe.questions_cadrage N`, 0 : sans limite), puis écrit le cahier des charges : des exigences mesurables, chacune avec ses scénarios QUAND/ALORS, relues par le responsable qualité. Le cahier des charges est publié dans le dépôt du projet au format [OpenSpec](https://github.com/Fission-AI/OpenSpec) (voir plus bas).
   Pour un jeu (dépôt Godot, ou objectif lancé avec `--jeu`), le chef de projet passe d'abord la main au **game designer**, qui peut poser ses propres questions, puis écrit `docs/game-design.md` : concept, boucle de jeu, contrôles, mécaniques, progression, un tableau d'équilibrage chiffré et le ressenti à vérifier. Le chef de projet le relit, puis vous le validez dans son ticket de validation (voir plus bas). Le chef de projet écrit ensuite les exigences à partir du document : chaque valeur d'équilibrage devient un scénario chiffré, chaque point de ressenti une démonstration que vous jouez à la recette.
2. **Validation** : vous validez le cahier des charges dans son ticket de validation.
3. **Architecture** : une fois les exigences rangées en versions, l'architecte peut d'abord poser ses questions, puis écrit `docs/architecture.md` (diagrammes de classes, de séquence et d'état en Mermaid, prévision de déploiement mémoire/CPU/GPU/disque) et le propose en pull request. Le chef de projet le relit, puis vous le validez dans son ticket de validation : Orchestratix fusionne alors la PR. Rien n'est découpé avant votre validation. Le dossier évolue ensuite avec le projet : quand un ticket reste bloqué malgré les relances, ou qu'une vérification échoue trois fois, le chef de projet en demande une révision, qui repasse par lui et par vous.
4. **Réalisation**, sans vous : découpage en tâches à partir de l'architecture, tests écrits d'abord, code, CI, relecture, fusion, campagnes de vérification. Un ticket bloqué est toujours repris automatiquement, quitte à tout remettre à plat.
5. **Recette** : quand une version est prête, un ticket « Recette de la version vX.Y » vous liste les démonstrations à jouer. Votre « OK » livre la version : étiquette et release dans Forgejo, journal des versions, archive de son changement OpenSpec. Une ligne `TST-004 KO : ce qui ne va pas` par démonstration ratée ouvre une anomalie pour l'équipe.

Toutes vos décisions passent par des **tickets de validation** : chacun est un ticket Forgejo du projet, avec l'étiquette `validation`, qui vous est assigné (game design, cahier des charges, architecture, recette). **Pour valider, écrivez « OK » en commentaire** (ou fermez le ticket). Chaque ticket donne les liens des fichiers à relire. Tout autre commentaire est un refus : il part à l'agent concerné, qui reprend son travail, et un nouveau ticket arrive quand c'est prêt, avec un lien vers le précédent. Une nouvelle demande part toujours dans un nouveau ticket plutôt qu'en commentaire. Pour le cahier des charges, citez les exigences à reprendre (`EXG-003 : …`), sinon toutes sont reprises. `orchestratix validations` liste les tickets en attente.

Les exigences sont écrites dans le dépôt du projet au format OpenSpec, sans avoir besoin d'installer l'outil : `openspec/specs/<capacité>/spec.md` décrit ce qui est livré, et chaque version à venir a son dossier `openspec/changes/vX.Y/` avec `proposal.md` (tickets globaux et périmètre), `tasks.md` (découpage, cases cochées à la fusion) et les deltas `ADDED`/`MODIFIED`/`REMOVED` par rapport à ce qui est livré. Les exigences pas encore rangées dans une version sont dans `openspec/changes/a-planifier/`. À la livraison, les deltas rejoignent `openspec/specs/` et le dossier passe dans `openspec/changes/archive/`. Le plan de vérification et la matrice de conformité restent dans `docs/`. Pour ajouter une exigence à la main : `orchestratix exigence ajouter "Le jeu doit afficher le score" --capacite score --scenario "Score : QUAND une brique est cassée ALORS le score augmente de 10"`.

Les agents peuvent aussi avoir des questions pendant le travail. Le **chef de projet y répond d'abord lui-même**, avec l'objectif, les exigences, les dossiers et le code sous les yeux. Il ne vous transmet que les vrais choix de produit ; une demande de fichier ne vous arrive jamais. Un poste a droit à deux tours de questions par ticket (trois pour l'architecte et le game designer avant d'écrire leur dossier), puis il fait au mieux.

#### Roue libre

En roue libre, le chef de projet prend **toutes** les décisions à votre place :

```sh
orchestratix roue-libre oui    # ou la case de la fenêtre, ou le bouton de l'accueil de la page web
orchestratix roue-libre non    # vous reprenez la main
```

- Le chef de projet ne vous pose plus de question et répond à celles de l'équipe, y compris celles qui vous attendaient déjà.
- Les dossiers, le cahier des charges et la recette sont validés sans vous, et les versions sont livrées. Une remarque que vous avez déjà écrite dans un ticket de validation est quand même suivie.
- **Personne ne joue les démonstrations** : le chef testeur les évite autant que possible, et celles qui restent sont notées « non jouée » dans le journal des versions.
- Chaque validation laisse un ticket Forgejo déjà fermé, avec les liens des fichiers. Pour revenir sur un choix, ouvrez un ticket qui dit quoi changer.

Une équipe déjà lancée en tient compte à son action suivante. Le réglage est `equipe.roue_libre` dans `config.toml`, coupé par défaut.

#### Les questions qui vous arrivent

Chaque question transmise devient un ticket Forgejo du projet, avec l'étiquette `question`, qui vous est assigné. Son titre commence par le poste de l'agent qui demande (par exemple « [Développeur] Quelle vitesse pour la balle ? ») et il donne les liens directs vers les fichiers concernés : modifications de la PR du ticket (ou sa branche), dossiers de game design et d'architecture de l'objectif, exigences. Vous y répondez en commentaire : la réponse est transmise à l'agent à la synchronisation suivante, puis le ticket est fermé. Tout reste donc tracé dans Forgejo. Fermer une question sans répondre laisse l'agent faire au mieux. En dev et en test, une question signale une spécification à améliorer : votre réponse est ajoutée au ticket et comptée dans les métriques.

Tout est visible aussi dans Forgejo : chaque agent y a son compte, les tickets y sont recopiés avec leur état, et vous pouvez y écrire vos propres tickets.

### L'équipe

Le déroulé complet, avec les échanges entre les agents et le chef d'orchestre et les livrables de chaque poste, est dans [docs/flux-de-l-equipe.md](docs/flux-de-l-equipe.md).

| Équipe | Postes |
|---|---|
| Direction | chef de projet (orchestre chaque étape, cadre les objectifs, reprend les tickets bloqués), architecte logiciel (dossier d'architecture et prévision de déploiement) |
| Game design | game designer (pour un jeu : document de game design avant les exigences) |
| Développement | responsable dev (découpage en tâches), développeur, relecteur, testeur dev (tests GUT d'abord) |
| Test | chef testeur (plan de vérification I/A/D/T), testeur (campagnes) |
| Qualité | responsable qualité (SMART, ménage de la forge, sécurité, audit), responsable release |

Orchestratix n'exécute jamais le code des agents : les tests tournent dans la CI de Forgejo, dans des conteneurs.

### Les compétences

Chaque poste reçoit des compétences (skills) : des consignes de métier ajoutées à son prompt quand elles servent, par exemple `godot4-gdscript` pour un projet Godot. Ce sont de courts fichiers Markdown : ceux de base sont dans [`skills/`](skills/), les vôtres dans `~/.config/orchestratix/skills/` (un fichier du même nom remplace celui de base, `actif: non` le coupe). Dans la fenêtre, la fiche de chaque agent liste ses compétences : décocher une case la coupe pour ce poste seulement (même chose avec `orchestratix competences --poste relecteur --desactiver NOM`, ou `--activer`). Les coupures sont dans `~/.config/orchestratix/skills/desactivees.txt` et une équipe déjà lancée les suit dès l'appel suivant. `orchestratix competences` liste celles de chaque poste, et le journal du ticket note celles qui ont servi. Les étapes possibles : `questions`, `exigences`, `reecriture`, `versions`, `plan`, `deblocage` (chef de projet), `architecture`, `decoupage` (responsable dev), `code`, `relecture`, `tests`, `plan-verification`, `campagne`, `smart`, `verifications` (responsable qualité).

```
---
nom: godot4-gdscript
description: Écrire et relire du GDScript pour Godot 4
roles: developpeur, relecteur          # ou « tous »
projet: godot                          # facultatif : type de projet exigé
mots: collision, rebond                # facultatif : mots dont l'un doit figurer dans le ticket
etapes: code, relecture                # facultatif : étapes du travail où elle sert
---
Consignes en Markdown…
```

## Le modèle

Les agents utilisent le modèle Ollama de `modeles.defaut` dans les réglages (voir « Réglages »). Choisissez-le selon votre machine : un mélange d'experts de 20 à 35 milliards de paramètres demande environ 32 Go de mémoire vive et 15 à 25 Go de disque (Ollama met les couches communes sur la carte graphique et les experts en mémoire vive) ; avec moins de mémoire, prenez un modèle plus petit. Le modèle réfléchit avant de répondre (`modeles.reflexion`, 0 pour répondre directement) : plus lent, plus sûr.

Pour changer de modèle : onglet « Modèles » de la page web, liste « Modèle » de la fenêtre, `orchestratix modele choisir NOM [--role ROLE]`, ou `./installer.sh --modele NOM` pour en télécharger un autre. Chaque rôle peut avoir le sien (`relecteur`, `testeur`, `chef`, `architecte`, `game-designer`, `responsable-dev`, `qualite`) ; sans choix, il prend celui du rôle dont il dépend. Le banc d'essai du dossier [`benchmark/`](benchmark/README.md) compare des modèles et des réglages sur des épreuves proches du travail des agents.

## Réglages

Tout ce qui peut changer d'une machine à l'autre est dans `~/.config/orchestratix/config.toml`, créé par `installer.sh` à partir de [`crates/orchestratix-config/config.toml`](crates/orchestratix-config/config.toml), qui explique chaque clé. Une clé absente prend sa valeur par défaut. `ORCHESTRATIX_CONFIG=/autre/fichier.toml` en désigne un autre.

| Clé | Exemple | Effet |
|---|---|---|
| `modeles.defaut` | `gpt-oss:20b` | modèle Ollama de tous les agents sans modèle propre |
| `modeles.relecteur`, `testeur`, `chef`, `architecte`, `game-designer`, `responsable-dev`, `qualite` | `modeles.relecteur = "gemma4:26b"` | modèle d'un seul rôle ; vide : celui du rôle dont il dépend |
| `modeles.reflexion` | `0` | tokens de réflexion avant chaque réponse (0 : réponse directe) |
| `modeles.contexte` | `32768` | fenêtre de contexte demandée à Ollama, en tokens |
| `ollama.url` | `http://127.0.0.1:11434` | adresse d'Ollama |
| `forgejo.url` | `http://127.0.0.1:3001` | adresse de Forgejo (`installer.sh` le déploie sur ce port) |
| `recherche_web.active` | `non` | coupe la recherche web de tous les agents |
| `recherche_web.url` | `http://127.0.0.1:8889` | adresse du SearXNG |
| `page_web.adresse` | `10.66.0.1:7878`, ou `non` | où écoute la page web du service ; `non` : pas de page |
| `godot.version`, `godot.gut` | `4.7.2`, `9.7.1` | versions installées et mises dans la CI des nouveaux projets |
| `ci.demarrage_minutes`, `ci.attente_minutes`, `ci.duree_max_minutes` | `10`, `60`, `20` | attentes de la CI et durée maximale des tests |
| `equipe.actions_par_ticket`, `equipe.echecs_de_suite` | `24`, `5` | actions au plus sur un ticket par séance ; échecs de suite avant l'arrêt |

Extrait de `config.toml` :

```toml
[modeles]
defaut = "gpt-oss:20b"
relecteur = "gemma4:26b"   # le relecteur a son propre modèle
reflexion = 0              # réponses directes, plus rapides

[recherche_web]
active = false
```

Les mêmes changements en ligne de commande :

```sh
orchestratix config                                         # valeurs en vigueur et écarts au défaut
orchestratix config modifier modeles.defaut gpt-oss:20b
orchestratix config modifier modeles.relecteur gemma4:26b   # ou : modele choisir gemma4:26b --role relecteur
orchestratix config modifier modeles.reflexion 0
orchestratix config modifier recherche_web.active non
orchestratix config modifier page_web.adresse 10.66.0.1:7878
orchestratix config remettre modeles.reflexion              # retour à la valeur par défaut
orchestratix config lire modeles.defaut                     # une valeur seule, pour un script
```

La page web les montre dans l'onglet « Réglages ». Les jetons (secrets) restent dans `~/.config/orchestratix/env`. Une option de la ligne de commande l'emporte, pour cette commande seulement : par exemple `orchestratix travailler 3 --modele gpt-oss:20b` ou `orchestratix demander --reflexion 0 …`.

## Où sont les données

| Quoi | Où |
|---|---|
| Base d'Orchestratix (tickets, journal, exigences) | `~/.local/share/orchestratix/orchestratix.db` |
| Réglages, jetons, mots de passe Forgejo, appareils du VPN | `~/.config/orchestratix/` |
| Forgejo | volume Docker `orchestratix_forgejo-data` |
| Exécuteur de CI | `deploy/forgejo/runner/` |
| VPN du PC | `/etc/wireguard/orchestratix.conf` |
| Journaux | `journalctl --user -u orchestratixd`, `equipe.log` à côté de la base |

`deploy/sauvegarde/sauvegarder.sh` sauvegarde tout cela d'un coup.

## Pour développer

```
crates/
  orchestratix-core/       modèle métier et interface des moteurs, sans dépendance externe
  orchestratix-ollama/     adaptateur Ollama
  orchestratix-scheduler/  file d'attente GPU (un appel de modèle à la fois)
  orchestratix-store/      stockage SQLite
  orchestratix-forgejo/    client de l'API Forgejo
  orchestratix-agents/     comportement des agents
  orchestratix-view/       ce que montrent les interfaces, lancement des commandes
  orchestratix-daemon/     service orchestratixd et page web
  orchestratix-bureau/     fenêtre egui (open space)
  orchestratix-cli/        commande orchestratix
deploy/                    Forgejo, VPN, service, fenêtre, sauvegarde
benchmark/                 banc d'essai des modèles
skills/                    compétences de base des agents
installer.sh               installation complète
```

Choix : la machine est dédiée aux modèles, donc Orchestratix reste sobre (un seul fil d'exécution pour le service, binaires optimisés, environ 3 Mo de RAM au repos, page web sans JavaScript). Identifiants en anglais, textes et documentation en français, `unsafe` interdit.

Avant une PR, les mêmes vérifications que la CI :

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## Contribuer

Les conventions, le flux de travail (TDD, petites PR, CI) et les vérifications à lancer avant une pull request sont dans [CONTRIBUTING.md](CONTRIBUTING.md).

## Licence

Orchestratix est distribué sous la [licence Apache 2.0](LICENSE). Vous pouvez l'utiliser, le modifier et le redistribuer librement, y compris dans un produit commercial, à condition de conserver la licence et l'avis de copyright ([NOTICE](NOTICE)) et de signaler les fichiers modifiés. La licence accorde aussi les droits sur les brevets des contributeurs.

Les contributions sont acceptées sous l'accord de contribution décrit dans [CONTRIBUTING.md](CONTRIBUTING.md#accord-de-contribution).
