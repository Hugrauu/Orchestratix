# Orchestratix

Orchestratix est une application Linux de bureau qui fait travailler ensemble les agents IA locaux d'Hugo comme les employés d'une entreprise : chacun a un poste, un responsable, des tâches et un budget de ressources. Hugo en est le dirigeant : il fixe les objectifs, valide les décisions sensibles et suit l'activité.

Le premier usage visé est une équipe de développement logiciel agile et autonome : un chef de projet écrit le backlog, des développeurs ouvrent des pull requests, un relecteur relit, un testeur teste, le tout sur une forge Forgejo locale et avec des modèles servis par Ollama.

> Projet privé. Aucune licence n'est accordée.

## État actuel

Étape 1 de la feuille de route (socle), en cours. Ce qui existe :

- le modèle métier : organigramme par équipes (direction, développement, test, qualité), fiches d'agents, tickets et leur cycle de vie (Nouveau, Planifié, En cours, Bloqué, En revue, Terminé, Abandonné) ;
- le cahier des charges (exigences EXG-… avec critère mesurable, priorité MoSCoW, version cible et état), le plan de vérification (vérifications TST-… avec leur méthode I/A/D/T et les exigences couvertes) et la matrice de conformité calculée sans modèle ;
- l'interface commune des moteurs d'inférence et un adaptateur Ollama (réponse, liste des modèles installés et chargés, déchargement) ;
- la file d'attente GPU : un seul appel de modèle à la fois, ordonné par priorité, qui regroupe les appels sur le modèle déjà chargé et décharge l'ancien avant d'en charger un autre ;
- le stockage SQLite des tickets et de leur journal ;
- un client Forgejo (lecture du dépôt, commit sur une nouvelle branche, pull request) ;
- l'agent développeur : il prend un ticket, lit le dépôt, demande le code au modèle sous forme de JSON contrôlé, vérifie la réponse et ouvre une pull request, puis la corrige si le relecteur le demande ;
- l'agent relecteur : il relit le diff de la pull request au regard des critères d'acceptation, approuve ou demande des changements, et escalade le ticket au chef de projet après trois renvois ;
- l'agent testeur, en TDD : il écrit d'abord les tests GUT du ticket sur une nouvelle branche, puis, une fois le code poussé par le développeur, attend la CI de Forgejo et renvoie le journal des tests au développeur en cas d'échec ;
- l'agent chef de projet : il découpe un objectif en tickets ordonnés, reprend les tickets bloqués (relance depuis la branche principale ou redécoupage) et calcule les métriques du projet ;
- l'agent intégrateur, sans modèle : il fusionne (squash) la pull request approuvée et testée, met d'abord la branche à jour si `main` a avancé, puis ferme le ticket ;
- un service de fond `orchestratixd` (service systemd) qui sert la page web de pilotage à distance, voir « Piloter depuis le téléphone » ;
- une ligne de commande `orchestratix` : `postes`, `modeles`, `demander`, `ticket`, `questions`, `repondre`, `exigence`, `verification`, `matrice`, `documents`, `depot`, `travailler`, `relire`, `tester`, `integrer`, `cycle`, `objectif`, `debloquer`, `equipe`, `synchroniser`, `menage`, `audit`, `recette`, `livrer`, `metriques`, `etat` ;
- le dépôt courant, sur lequel travaillent les agents : `orchestratix depot liste` (dépôts Forgejo accessibles), `depot choisir proprietaire/nom` (écrit `ORCHESTRATIX_DEPOT` dans `~/.config/orchestratix/env`), `depot creer NOM --objectif "instructions"` (dépôt privé avec un projet Godot 4 vide, les tests GUT en CI et les comptes des agents, qui devient le dépôt courant ; les instructions deviennent un objectif que le chef de projet cadre au prochain tour de l'équipe). `objectif`, `matrice` et `audit` prennent le dépôt courant si `--depot` est omis ;
- `orchestratix etat` (ou `etat --suivre`) : qui travaille et sur quel ticket, qui attend son tour, la file GPU (modèle, débit), les tickets, la CI, les questions en attente et l'état de la machine (CPU, RAM, GPU, VRAM, température, disque) et sa consommation électrique : la carte graphique est mesurée par le pilote amdgpu, le processeur par son compteur RAPL s'il est lisible (sinon estimé d'après sa charge, de 10 à 65 W), le reste du PC compté 30 W ; l'énergie est cumulée par séance et au total. `orchestratix equipe` note son activité dans la base au fil de l'eau ; c'est ce que lira l'interface graphique ;
- les ordres du directeur : pendant qu'`orchestratix equipe` tourne, une commande qui fait travailler un agent (`travailler`, `relire`, `tester`, `integrer`, `cycle`, `debloquer`, `menage`, `objectif`) n'attend pas la fin de la séance : elle devient un ordre, traité juste après l'étape en cours, avant ce que le chef de projet avait prévu. `orchestratix ordre liste` les montre, `orchestratix ordre annuler N` en retire un.

## Organisation du code

```
Cargo.toml                    workspace Cargo
crates/
  orchestratix-core/          modèle métier et interface des moteurs, sans dépendance externe
  orchestratix-ollama/        adaptateur Ollama (API native)
  orchestratix-scheduler/     file d'attente GPU
  orchestratix-store/         stockage SQLite (tickets et journal)
  orchestratix-forgejo/       client de l'API Forgejo
  orchestratix-view/          ce que montrent les interfaces (état de l'équipe et de la machine, en lecture seule) et lancement des commandes
  orchestratix-agents/        comportement des agents (chef de projet, développeur, relecteur, testeur, intégrateur) synchronisation des tickets avec Forgejo et ménage
  orchestratix-daemon/        binaire orchestratixd (service de fond, page web)
  orchestratix-cli/           binaire orchestratix (ligne de commande)
```

Prévu ensuite : sprints et rituels (point quotidien, revue de sprint), adaptateur llama.cpp.

Choix de conception :

- **Sobriété** : la machine est dédiée aux modèles. Le service tourne sur un seul fil d'exécution et les binaires de production sont optimisés et allégés (`lto`, `strip`). Au repos, `orchestratixd` occupe environ 3 Mo de RAM.
- **Cœur indépendant** : `orchestratix-core` ne connaît ni Ollama, ni Forgejo, ni l'interface. Tout le reste s'appuie sur lui.
- **Identifiants en anglais, textes en français** : le code suit les conventions Rust, les messages et la documentation sont en français.

## Interface graphique

`orchestratix-bureau`, ou l'entrée « Orchestratix » du menu des applications d'Ubuntu (posée par `installer.sh`), ouvre la fenêtre d'Orchestratix :

- en haut : l'équipe (au travail ou arrêtée), le dépôt courant (liste déroulante des dépôts Forgejo) et le bouton « Nouveau dépôt… » (nom et instructions de départ), les questions du chef de projet et le bouton pour lancer ou arrêter l'équipe (`orchestratix equipe` tourne alors en fond, sa sortie va dans `equipe.log` à côté de la base), puis le modèle chargé, le débit, la file GPU, les tickets, les exigences conformes, l'électricité et la CI ;
- à gauche : l'état de la machine (CPU, RAM, GPU, VRAM, température, disque, consommation) et la CI de chaque dépôt : branche principale et PR ouvertes, verte, rouge ou en cours, avec les vérifications en échec et un lien vers leur journal ;
- au centre : l'open space vu de dessus, dessiné en formes simples. Chaque agent est à son bureau, dans la zone de son équipe ; une bulle dit sur quel ticket il travaille, un câble le relie à la salle GPU quand le modèle génère pour lui, et ceux qui attendent la file GPU font la queue à la machine à café. Aux murs, des affiches de motivation et une horloge. Un clic sur un agent ouvre sa fiche à droite : son ticket, la CI de sa PR, le journal du ticket et le fil d'actualité ;
- en bas : la ligne de commande, avec les commandes disponibles à côté. Tout ce qui y est tapé est passé tel quel au programme `orchestratix` (mêmes options, mêmes règles : une commande d'agent devient un ordre si l'équipe travaille) ;
- le bouton des questions ouvre les questions du chef de projet ; chaque réponse passe par `orchestratix repondre`.

Lancée depuis le menu, la fenêtre ne passe pas par `~/.bashrc` : elle lit elle-même `~/.config/orchestratix/env` (jetons Forgejo, adresse d'Ollama…) et le passe aux commandes qu'elle lance ; une variable déjà définie dans l'environnement l'emporte. Un clic droit sur l'icône propose « Ouvrir en rendu CPU ».

La CI est relevée par `orchestratix equipe` toutes les 30 secondes (lecture seule dans Forgejo) et visible aussi dans `orchestratix etat`.

La fenêtre ne fait que lire la base et lancer `orchestratix` : aucune règle n'y est recopiée. Elle se redessine une fois par seconde (12 fois pendant qu'un agent marche jusqu'à la machine à café), et plus du tout quand elle est cachée. `orchestratix-bureau --rendu-cpu` la dessine sur le processeur (Mesa llvmpipe), sans prendre de mémoire vidéo aux modèles ; mesuré dans un conteneur sans carte graphique : environ 125 Mo de RAM et 2 % d'un cœur.

## Piloter depuis le téléphone

Le service `orchestratixd` (installé et démarré par `installer.sh`, service systemd de l'utilisateur) tourne seul, même sans session ouverte ni fenêtre. Il sert une page web légère (HTML sans JavaScript, quelques Mo de RAM, rien sur la carte graphique) qui n'est calculée que lorsqu'on l'ouvre. Elle est rangée en onglets :

- **Accueil** : l'équipe (bouton pour la lancer ou l'arrêter), les questions du chef de projet avec un champ pour répondre (`orchestratix repondre`), les dernières nouvelles ;
- **Équipe** : chaque agent, la file GPU, l'état de la machine et sa consommation ;
- **Tickets** : nouvel objectif (cadré par le chef de projet) ou ticket direct sur le dépôt courant, ordres en attente, tickets ouverts, CI ;
- **Métriques** : celles d'`orchestratix metriques`, les exigences conformes et l'électricité ;
- **Journal** ;
- **Commandes** : mêmes commandes que dans le terminal (une commande d'agent devient un ordre si l'équipe travaille), avec la sortie de chacune ;
- **Mise à jour** : `deploy/acces-distant/mettre-a-jour.sh` (git pull sur `main`, recompilation des programmes installés, redémarrage du service), sans sudo ; l'équipe continue de travailler. Le dépôt local doit être sur `main` sans modification. Les paquets, Ollama et Forgejo restent l'affaire d'`./installer.sh`.

Comme la fenêtre, la page ne fait que lire la base et lancer `orchestratix`. Elle est réservée au VPN : aucun service dans le cloud.

```sh
deploy/acces-distant/wireguard.sh --hote ADRESSE_PUBLIQUE_DE_LA_BOX
```

Le script crée un VPN WireGuard entre le PC (10.66.0.1) et le téléphone, démarré avec la machine, fait écouter la page sur `10.66.0.1:7878` et affiche deux QR codes : la configuration à scanner dans l'application WireGuard du téléphone, puis le lien d'entrée (avec le jeton `ORCHESTRATIX_WEB_JETON`, à ouvrir une seule fois : un cookie garde ensuite l'accès). Il reste à rediriger le port UDP 51820 de la box vers le PC. `--hote` doit être l'adresse publique de la box (Freebox : Paramètres › Nom de domaine, `xxx.freeboxos.fr`), jamais une adresse locale comme 192.168.1.254 ; relancer le script avec une autre adresse met à jour la configuration et réaffiche le QR code. `--appareil NOM` ajoute un autre appareil.

`deploy/acces-distant/desactiver-vpn.sh` coupe le VPN (plus aucun accès de l'extérieur, même après un redémarrage) et `activer-vpn.sh` le rallume ; la configuration et les appareils sont gardés.

Réglages (`~/.config/orchestratix/env`) : `ORCHESTRATIX_WEB_ADRESSE` (défaut `127.0.0.1:7878`, `non` pour couper la page), `ORCHESTRATIX_WEB_JETON` et `ORCHESTRATIX_SOURCES` (dossier des sources, pour la mise à jour). Journal : `journalctl --user -u orchestratixd`.

## Installation en une commande

Sur Ubuntu 26.04, depuis la racine du dépôt :

```sh
./installer.sh
```

Le script vérifie et installe ce qui manque, puis déploie tout. On peut le relancer sans risque : il saute ce qui est déjà fait.

1. Paquets système (`build-essential`, `git`, `curl`, `python3`, Docker et `docker compose`) ; vous êtes ajouté au groupe `docker`.
2. Rust avec rustup, si `cargo` est absent, puis compilation et installation de `orchestratix` et de la fenêtre `orchestratix-bureau` dans `~/.local/bin`, avec l'entrée « Orchestratix » dans le menu des applications (icône et lanceur dans `~/.local/share`) et les bibliothèques OpenGL de Mesa dont elle a besoin.
3. Godot 4.7.2 (version officielle, la même que la CI des agents) dans `~/.local/share/godot`, avec la commande `godot` dans `~/.local/bin` : elle sert au banc d'essai des modèles et à lancer le jeu.
3. Ollama (script officiel, mis à jour s'il est plus ancien que la 0.30), réglé pour ne garder qu'un modèle en mémoire, puis téléchargement de `qwen3.6:35b-a3b` (environ 24 Go, voir « Le modèle » plus bas).
4. Forgejo 15 (version à support long) et son exécuteur de CI, dans Docker (`deploy/forgejo/compose.yml`), sur http://127.0.0.1:3000 uniquement.
5. Un compte Forgejo par agent, en plus du vôtre (administrateur) : `developpeur`, `relecteur`, `testeur`, `integrateur`, `chef-de-projet` et `menage`, chacun avec son jeton et le droit d'écriture sur le dépôt. Dans Forgejo, on voit ainsi qui a fait quoi, et le relecteur peut vraiment approuver la PR du développeur. Les mots de passe sont dans `~/.config/orchestratix/forgejo-mots-de-passe`.
6. Un dépôt privé `<vous>/jeu` avec un projet Godot 4 vide et le workflow de tests GUT, prêt pour les agents.
7. Les variables `ORCHESTRATIX_*` dans `~/.config/orchestratix/env`, chargé par `~/.bashrc`.

Pour mettre à jour Orchestratix après un `git pull`, relancez `./installer.sh`, ou seulement `cargo install --locked --path crates/orchestratix-cli --root ~/.local` (et `--path crates/orchestratix-bureau` pour la fenêtre) : les commandes sont les copies de `~/.local/bin`, que `cargo build` ne remplace pas.

Options : `--utilisateur NOM`, `--depot NOM`, `--modele NOM`, `--sans-ollama`, `--sans-modele`, `--sans-forgejo`, `--sans-interface`, `--sans-godot` (voir `./installer.sh --aide`). Ensuite, dans un nouveau terminal :

```sh
orchestratix objectif "Un pong à deux joueurs avec un score" --depot hugo/jeu
orchestratix equipe
```

Pour arrêter ou relancer la forge : `docker compose -f deploy/forgejo/compose.yml stop` (ou `start`). Les données de Forgejo sont dans le volume Docker `orchestratix_forgejo-data`.

L'exécuteur de CI a accès au Docker de la machine pour lancer les conteneurs des tests : c'est l'équivalent d'un accès administrateur, acceptable sur une machine personnelle qui ne fait tourner que vos propres dépôts.

## Le modèle

Tous les agents partagent par défaut **Qwen3.6 35B-A3B** (`qwen3.6:35b-a3b`, licence Apache 2.0), un mélange d'experts : 35 milliards de paramètres, dont 3 milliards seulement servent à chaque token. Il est trop gros pour une carte de 8 Go (environ 24 Go), mais ce n'est pas un problème : depuis la 0.30, Ollama met sur la carte les couches communes (attention, cache) et laisse les experts en mémoire vive, que le processeur lit vite puisque peu d'entre eux travaillent à la fois.

- Il faut 32 Go de mémoire vive et environ 28 Go libres sur le disque.
- `orchestratix modeles` (ou `ollama ps`) montre la part en VRAM et la part en mémoire vive une fois le modèle chargé.
- Le modèle réfléchit avant chaque réponse, avec 4 096 tokens de réflexion en plus du budget de la réponse (`ORCHESTRATIX_REFLEXION` ou `--reflexion`, 0 pour répondre directement). C'est plus lent, mais les réponses sont plus sûres. Un modèle qui ne sait pas réfléchir répond directement.
- Pour revenir à l'ancien modèle, ou en essayer un autre : `ORCHESTRATIX_MODELE=qwen2.5-coder:7b` dans `~/.config/orchestratix/env`, ou `./installer.sh --modele NOM`. Les variables `ORCHESTRATIX_MODELE_RELECTEUR`, `_TESTEUR`, `_CHEF`, `_RESPONSABLE_DEV` et `_QUALITE` changent le modèle d'un seul rôle.

### Comparer des modèles

Le banc d'essai du dossier [`benchmark/`](benchmark/README.md) compare des modèles et des réglages sur des épreuves proches du travail des agents.

## Prérequis (installation à la main)

- Ubuntu 26.04 (seule cible visée).
- Rust stable via [rustup](https://rustup.rs) ; la version est fixée par `rust-toolchain.toml` (version minimale : 1.89, édition 2024).
- [Ollama](https://ollama.com) en local, avec au moins un modèle (par exemple `ollama pull qwen3.6:35b-a3b`).
- [Forgejo](https://forgejo.org) en local pour faire travailler les agents (voir plus bas).

```sh
sudo apt install build-essential
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```

## Compiler et lancer

```sh
cargo build --release
./target/release/orchestratix postes
./target/release/orchestratix modeles
./target/release/orchestratix demander -m qwen3.6:35b-a3b -s "Tu es développeur Godot." "Écris un script GDScript qui fait clignoter un Label."
./target/release/orchestratixd          # Ctrl+C pour arrêter
```

L'adresse d'Ollama se règle avec `--ollama` ou `ORCHESTRATIX_OLLAMA_URL` (par défaut `http://127.0.0.1:11434`). Le niveau de journal se règle avec `ORCHESTRATIX_LOG` (par exemple `ORCHESTRATIX_LOG=debug`).

### Faire travailler les agents

1. Dans Forgejo, créez un dépôt avec au moins un premier commit (par exemple `hugo/jeu`).
2. Créez un jeton d'accès : avatar en haut à droite › **Paramètres** › **Applications** › « Générer un nouveau jeton ». Donnez-lui un nom (`orchestratix`) et les permissions **Lecture et écriture** pour **repository** et pour **issue** (commentaires des PR). Copiez-le tout de suite : Forgejo ne le réaffiche plus.
3. Donnez le jeton à Orchestratix, par exemple à la fin de `~/.bashrc` (puis ouvrez un nouveau terminal) :

   ```sh
   export ORCHESTRATIX_FORGEJO_TOKEN=le_jeton
   export ORCHESTRATIX_FORGEJO_URL=http://127.0.0.1:3000   # valeur par défaut
   ```

   Pour vérifier qu'il fonctionne (doit afficher `"full_name":"hugo/jeu"`) :

   ```sh
   curl -s -H "Authorization: token $ORCHESTRATIX_FORGEJO_TOKEN" \
       http://127.0.0.1:3000/api/v1/repos/hugo/jeu | grep -o '"full_name":"[^"]*"'
   ```

4. Créez un ticket et lancez le développeur :

   ```sh
   orchestratix ticket creer "Afficher le score" --depot hugo/jeu \
       -d "Le joueur doit voir son score en haut à gauche." \
       -c "Un Label montre le score" -c "Le score augmente de 1 à chaque point"
   orchestratix travailler 1 --modele qwen3.6:35b-a3b
   orchestratix ticket voir 1
   ```

Le développeur écrit ses fichiers en un commit sur la branche `orchestratix/ticket-<n>-<essai>` et ouvre une pull request vers la branche principale. Le ticket passe « En revue ». Si le modèle répond mal deux fois de suite, le ticket passe « Bloqué » avec la raison dans son journal, et `orchestratix travailler` peut le relancer.

Ensuite, le relecteur relit la pull request :

```sh
orchestratix relire 1
```

S'il demande des changements, ses remarques sont publiées sur la PR et le ticket repasse « En cours » ; `orchestratix travailler 1` fait alors corriger la même PR par le développeur. Pour tout enchaîner seul :

```sh
orchestratix cycle 1
```

### Tests Godot

L'équipe travaille en TDD. Le testeur écrit d'abord les tests GUT du ticket dans `test/` (un test par critère d'acceptation, il ne peut pas toucher au code du jeu), sur une nouvelle branche `orchestratix/ticket-…`. Le développeur voit ces tests, écrit le code pour les faire passer sur la même branche (il ne peut pas modifier `test/`) et ouvre la pull request. Le testeur n'exécute jamais de code lui-même : c'est la CI de Forgejo qui lance Godot sans écran, dans un conteneur. Il faut donc, une fois par dépôt :

1. Installer un exécuteur [Forgejo Actions](https://forgejo.org/docs/latest/admin/actions/) (`forgejo-runner`) avec l'étiquette `docker`, et activer Actions sur le dépôt (`installer.sh` le fait).
2. Lancer `orchestratix depot preparer hugo/jeu` : une pull request ajoute `.forgejo/workflows/tests-godot.yml` (Godot 4.7.2 et GUT 9.7.1, versions modifiables en tête du fichier) et un test d'exemple. Fusionnez-la.

Ensuite :

```sh
orchestratix tester 1     # tests d'abord, ou verdict de la CI si la PR existe
```

Si la CI échoue, le workflow publie la fin du journal des tests en commentaire sur la PR ; le testeur le transmet au développeur et le ticket repasse « En cours ». Si elle réussit, les critères d'acceptation sont cochés dans le ticket Forgejo et la PR passe en relecture. Comme les tests vérifient déjà les critères, le relecteur ne bloque plus que pour un vrai bug ou du code sans rapport avec le ticket.

### Intégration

```sh
orchestratix integrer 1
```

L'intégrateur ne fusionne que si le commit en tête de la PR est à la fois celui approuvé par le relecteur et celui testé, et si la CI est verte. Si `main` a avancé entre-temps, il fusionne `main` dans la branche, attend la CI sur le nouveau commit, puis fusionne la PR (squash, branche supprimée) ; le ticket passe « Terminé ». En cas de conflit, le ticket passe « Bloqué » pour le chef de projet ; si la CI échoue après la mise à jour, le ticket repart chez le développeur. Une PR déjà fusionnée à la main clôt simplement le ticket.

`orchestratix cycle 1` enchaîne tests d'abord, code, CI, relecture et fusion, jusqu'au ticket terminé : chaque ticket vert part dans `main` aussitôt (intégration au fil de l'eau) ; `--sans-fusion` s'arrête à la PR testée et approuvée.

Au troisième renvoi (relecture ou tests), le ticket passe « Bloqué » pour le chef de projet.

### Chef de projet et équipe autonome

```sh
orchestratix objectif "Ajouter un écran de fin avec le score" --depot hugo/jeu
orchestratix equipe
orchestratix metriques
```

`objectif` enregistre l'objectif et lance son **cadrage** par le chef de projet :

1. **Questions** : il vous pose quelques questions courtes (valeurs chiffrées, choix, priorités, hors périmètre), par tours de 5 au plus, 3 tours au plus, au moins un. Elles s'affichent dans le terminal et en commentaire du ticket Forgejo de l'objectif. Répondez avec `orchestratix repondre Q-3 "3 vies"`, ou en commentaire Forgejo, une réponse par ligne : `Q-3 : 3 vies`. `orchestratix questions` liste celles qui attendent.
2. **Exigences** : quand les réponses suffisent, il écrit le cahier des charges : exigences « Le jeu doit… » avec un critère mesurable, une priorité et une version (v0.1 pour le minimum qui fonctionne).
3. **Relecture par le responsable qualité** : d'abord un contrôle de forme sans modèle (énoncé en « doit », critère présent et sans mot vague comme rapide, facile, intuitif…, version vX.Y), puis une revue SMART par le modèle (spécifique, mesurable, atteignable, réaliste, vérifiable dans le jeu). Une exigence refusée est réécrite par le chef de projet avec le motif.
4. **Validation** : vous relisez (`orchestratix exigence liste`) et validez la référence (`orchestratix exigence valider --depot …`), ou demandez une réécriture (`exigence etat EXG-4 a-reprendre --note "motif"`).
5. **Versions** : le chef de projet range les exigences validées en tickets globaux (« [v0.1] Raquette et commandes »), reliés à leurs exigences, puis chacun est découpé en tâches (au plus 8) avec leurs critères d'acceptation.
6. **Découpage par le responsable dev** : chaque ticket global est découpé en tâches (au plus 8), chacune reliée aux exigences qu'elle sert ; toutes les exigences du ticket global doivent être servies. Avant le premier découpage d'un dépôt, le responsable dev écrit la note d'architecture `docs/architecture.md` (structure, conventions, choix techniques) sur la branche principale ; elle guide ensuite chaque découpage et le développeur la lit avec le reste du dépôt.
7. **Plan de vérification** : dès que des exigences sont validées, le chef testeur écrit les vérifications qui les couvrent, chacune avec sa méthode (I, A, D ou T), sa procédure et son critère de réussite. Le testeur dev cite l'exigence vérifiée (`# EXG-001`) au-dessus de chaque test qu'il écrit. Le responsable qualité relit chaque vérification : si elle ne prouve pas vraiment ses exigences (procédure floue, méthode mal choisie), il l'écarte avec sa raison et le chef testeur en écrit une autre en tenant compte du refus. Après deux refus pour la même exigence, la vérification suivante est acceptée sans relecture : aucune exigence ne reste sans vérification.
8. **Campagne de vérification** : quand un ticket global est terminé, le testeur vérifie ses exigences sur la branche principale. **T** sans modèle : CI verte et chaque exigence citée dans un test de `test/`. **I** et **A** : le modèle lit le code et rend un verdict argumenté. **D** : jouées par vous à la recette (`orchestratix verification resultat TST-… ok`). Chaque échec ouvre une anomalie prioritaire pour le responsable dev ; une fois l'anomalie corrigée, la vérification repasse. Tant que la vérification échoue, une nouvelle anomalie est ouverte après chaque correction, sans limite. La matrice de conformité est republiée dans `docs/` après chaque campagne.

9. **Recette et livraison** : quand l'audit d'une version ne trouve plus rien à redire, `equipe` vous l'annonce. `orchestratix recette --depot … --version v0.1` liste les démonstrations à jouer, avec leur procédure et leur critère de réussite ; notez chaque résultat avec `verification resultat TST-… ok` (ou `ko`, puis une anomalie pour l'équipe). `orchestratix livrer --depot … --version v0.1` valide la recette : le responsable release (compte `integrateur`) refuse tant que l'audit bloque ou qu'une démonstration manque, puis met à jour les documents et `docs/journal-des-versions.md` (exigences livrées, travail réalisé, anomalies corrigées, recette), et crée l'étiquette git `v0.1` et la release dans Forgejo.

Le cahier des charges est publié dans `docs/` du dépôt à chaque étape. Pendant qu'il attend vos réponses, l'équipe continue les autres tickets. `--sans-cadrage` garde l'ancien fonctionnement : l'objectif est découpé directement en tâches.

`equipe` fait ensuite travailler tout le monde sans intervention : le ticket le plus prioritaire passe par le testeur (tests d'abord), le développeur, la CI, le relecteur et l'intégrateur, puis le suivant, jusqu'à ce que l'objectif soit atteint. À la fin, il dit ce qui attend de vous (questions, validation, tickets bloqués).

Le chef de projet est le chef d'orchestre : après chaque action d'un agent, la main lui revient et il annonce la suivante (« Chef de projet : ticket #4 → développeur »). L'aiguillage suit des règles fixes, sans appel au modèle (un 7B à chaque étape coûterait trop de temps GPU) : ménage et sécurité d'abord s'il reste des branches ou des PR à ranger, puis tickets bloqués, cadrage et relecture SMART des objectifs (sauf ce qui vous attend), plan de vérification et sa relecture par la qualité, objectifs à découper, campagnes de vérification, et enfin l'étape suivante du ticket le plus prioritaire, un ticket à la fois jusqu'à sa fusion. Le ménage passe aussi dès qu'une action laisse des restes (fusion, relance, redécoupage, abandon).

Pour repartir de zéro : `orchestratix ticket abandonner --tous` (ou des numéros), puis `orchestratix menage` ferme les PR et supprime les branches des tickets abandonnés. `orchestratix --version` affiche le commit compilé, pour vérifier quelle version tourne vraiment.

Quand un ticket est bloqué, le chef de projet le reprend (`orchestratix debloquer 3` pour le faire à la main) :

- PR en conflit avec la branche principale : la PR est fermée et le ticket relancé depuis la branche principale, sans appel au modèle ;
- sinon le modèle réécrit le ticket plus clairement (un seul ticket : relance depuis la branche principale, deux fois au plus) ou le redécoupe en 2 à 4 tâches qui prennent sa place dans la file ; un ticket qui ne se découpe pas est remplacé par un seul ticket réécrit, et les tickets « écrire les tests » sont écartés (le testeur les écrit déjà) ;
- si les réponses du développeur ont été coupées (trop longues ou en boucle), la simple relance est interdite : le ticket est redécoupé en tâches plus petites ;
- une tâche peut être redécoupée deux fois de suite ; au-delà, et après deux relances, elle est **remise à plat** : le compte des relances repart de zéro et le ticket, réécrit, repart de la branche principale ;
- si le modèle ne donne pas de réponse valable, le ticket repart quand même de la branche principale, tel quel.

Aucun ticket ne reste bloqué en attendant votre décision : le flux reprend toujours.

Un ticket qui demande trop d'actions dans une séance est mis de côté pour ne pas tourner en rond ; quand il ne reste plus rien d'autre, `equipe` fait un nouveau tour et reprend les tickets mis de côté, tant qu'un tour a fait avancer quelque chose (au moins un ticket terminé). Sinon, la séance s'arrête et liste ces tickets, repris automatiquement au prochain `equipe`. Vous pouvez toujours forcer un ticket à repartir de zéro avec `orchestratix debloquer N --relancer`, ou l'abandonner avec `orchestratix ticket abandonner N`.

Pendant le cadrage, une question déjà posée que le modèle repropose est simplement ignorée ; s'il n'a rien de neuf à demander, il passe à l'écriture des exigences.

### Responsable qualité : ménage, sécurité et audit

Le responsable qualité (compte Forgejo `menage`, modèle du relecteur sauf `ORCHESTRATIX_MODELE_QUALITE`) relit les exigences (SMART) et le plan de vérification, comme décrit plus haut. Il range aussi la forge derrière l'équipe, au début et à la fin de chaque `equipe`, ou à la demande avec `orchestratix menage` (`--essai` pour voir ce qu'il ferait sans rien changer). Le ménage n'appelle aucun modèle et ne touche qu'à ce qu'Orchestratix a créé :

- les pull requests ouvertes sur une branche `orchestratix/ticket-…` qu'aucun ticket en cours ne suit (ticket terminé, abandonné, relancé ou inconnu) sont fermées avec un commentaire ;
- les branches `orchestratix/ticket-…` sans pull request ouverte et qu'aucun ticket en cours ne suit sont supprimées ;
- les tickets Forgejo publiés par Orchestratix mais rattachés à aucun ticket de la base (doublon, ancienne base) sont fermés avec un commentaire.

La branche principale, vos branches, la branche du workflow de tests et les tickets écrits à la main ne sont jamais touchés.

Après le ménage, il cherche sans modèle des failles évidentes dans les scripts de la branche principale (`.gd`, `.tscn`, `.cfg`, `.json`, `.env`…) : commandes système (`OS.execute`…), accès réseau (le jeu reste local), code évalué à la volée, secret écrit en clair. Chaque alerte ouvre une anomalie prioritaire « [SÉCU] fichier : motif » pour l'équipe dev ; si c'est voulu, abandonnez-la.

`orchestratix audit --depot hugo/casse-briques [--version v0.1]` dit ce qui empêche encore la recette : exigences non validées, sans vérification ou non conformes, vérifications pas encore relues ou pas encore passées, anomalies ouvertes (dont la sécurité), tâches pas terminées, et les démonstrations qu'il vous restera à jouer.

### Organisation et documents du projet

L'équipe suit l'organigramme d'une équipe logicielle (`orchestratix postes`). Hugo est le directeur : il répond aux questions du chef de projet, valide le cahier des charges et la recette de chaque version.

| Équipe | Postes |
|---|---|
| Direction | chef de projet |
| Développement | responsable dev, développeur, relecteur, testeur dev |
| Test | chef testeur, testeur |
| Qualité | responsable qualité, responsable release |

Les exigences et les vérifications sont tenues dans la base. Les agents les rempliront au fil des prochaines étapes ; on peut déjà les gérer à la main :

```sh
orchestratix exigence ajouter "Le jeu doit afficher le score" --critere "visible en permanence en haut de l'écran" --version v0.1 --depot hugo/casse-briques
orchestratix exigence etat EXG-1 relue --note "SMART"     # responsable qualité
orchestratix exigence valider --depot hugo/casse-briques   # Hugo valide la référence
orchestratix verification ajouter "Score affiché" --methode D --exigences EXG-1 --depot hugo/casse-briques
orchestratix verification resultat TST-1 ok --note "vu à la recette"
orchestratix matrice --depot hugo/casse-briques
orchestratix documents --depot hugo/casse-briques
```

Une exigence passe par brouillon → relue (SMART) → validée par Hugo ; une réécriture la remet en brouillon. Méthodes de vérification : **I** inspection, **A** analyse, **D** démonstration (jouée par Hugo), **T** test automatique. Une exigence est conforme quand toutes ses vérifications ont réussi à leur dernière exécution.

`orchestratix documents` écrit `docs/cahier-des-charges.md`, `docs/plan-de-verification.md` et `docs/matrice-de-conformite.md` sur la branche principale du dépôt, en un commit et seulement s'ils ont changé : l'historique git garde chaque version du cahier des charges. `ticket creer --exigences EXG-1,EXG-2` relie un ticket aux exigences qu'il sert. Une **anomalie** (`ticket creer --anomalie`, ou un ticket Forgejo avec l'étiquette `anomalie`, importé en priorité haute) passe avant les nouvelles tâches de même priorité.

### Tickets dans Forgejo

Les tickets d'Orchestratix sont recopiés dans les tickets (issues) du dépôt Forgejo : `equipe` synchronise au début de chaque tour et à la fin, `orchestratix synchroniser` le fait à la demande. Chaque ticket y montre sa description, ses critères d'acceptation (cochés une fois terminé), son objectif ou ses tâches, sa pull request (fermée automatiquement à la fusion grâce à « Closes #n ») et son état sous forme d'étiquette `état/…`. Le journal est publié en commentaires.

Chaque étiquette `état/…` porte la définition de son état (visible dans la liste des étiquettes et en infobulle) : Nouveau (objectif à cadrer ou à découper), Planifié (dans la file, par priorité), En cours (tests puis code), En revue (PR ouverte : CI, relecture, fusion), Bloqué (le chef de projet le reprend ou attend votre décision), Terminé, Abandonné. Les définitions sont remises à jour à chaque synchronisation.

Les liens entre tickets sont des dépendances natives de Forgejo (« Bloqué par » / « Bloque ») :

- un objectif est bloqué par chacun de ses tickets ;
- chaque tâche a un ticket « [Tests] … » (étiquette `tests`) pour la rédaction des tests par le testeur, qui la bloque : il se ferme dès que les tests sont écrits sur la branche de la tâche, et se rouvre si la tâche repart de zéro.

Les dépendances sont actives par défaut dans Forgejo ; si elles sont désactivées dans les paramètres du dépôt, Orchestratix le signale dans le journal et continue sans. Avant de fermer un ticket encore bloqué (objectif abandonné, par exemple), il retire ses dépendances ouvertes, sinon Forgejo refuserait. Le ménage ferme les tickets « [Tests] » qu'aucune tâche ne suit plus.

Vous pouvez aussi écrire vos propres tickets dans Forgejo : un ticket ouvert à la main est importé comme objectif, que le chef de projet découpera, ou comme tâche directe s'il porte l'étiquette `tâche` (étiquette `urgent` pour la priorité urgente, lignes `- [ ] …` reprises comme critères d'acceptation). Fermer un ticket à la main l'abandonne, sauf si sa pull request est déjà fusionnée.

Les dépôts déjà connus d'Orchestratix sont synchronisés d'office ; pour qu'un dépôt sans aucun ticket soit surveillé, passez-le à `equipe --depot hugo/pong` ou dans `ORCHESTRATIX_DEPOT` (l'installateur le règle).

`metriques` affiche les objectifs atteints, les tickets par état, le délai moyen d'un ticket, le taux d'approbation en première relecture, le taux d'échec de la CI et les interventions du chef de projet. `--modele-chef` (ou `ORCHESTRATIX_MODELE_CHEF`) lui donne un autre modèle que le développeur. `--modele-responsable-dev` (ou `ORCHESTRATIX_MODELE_RESPONSABLE_DEV`) fait de même pour le responsable dev, qui prend par défaut le modèle du chef de projet.

Chaque agent agit sous son propre compte Forgejo si son jeton est fourni : `ORCHESTRATIX_FORGEJO_TOKEN_DEVELOPPEUR`, `_RELECTEUR`, `_TESTEUR`, `_INTEGRATEUR`, `_CHEF` (qui publie aussi les tickets) et `_MENAGE` ; sans jeton, il utilise le jeton principal. Forgejo interdit à un compte d'approuver sa propre pull request : si développeur et relecteur partagent un compte, l'avis du relecteur est publié comme commentaire avec le verdict en tête. Le relecteur travaille à température nulle ; `--modele-relecteur` (ou `ORCHESTRATIX_MODELE_RELECTEUR`) lui donne un autre modèle que le développeur.

Garde-fous : réponse JSON imposée par un schéma pour le chef de projet, le relecteur et le testeur ; le développeur, lui, écrit en texte simple (un « RÉSUMÉ : », puis un bloc « FICHIER : chemin » suivi du fichier complet dans un bloc de code), bien plus facile à tenir pour un petit modèle que des fichiers entiers glissés dans des chaînes JSON, et un bloc non fermé (réponse coupée) est refusé. Au plus 12 fichiers par ticket, chemins limités au dépôt, `.git`, `.forgejo`, `.github` et fichiers `.env` interdits, branche principale jamais modifiée directement.

La base de données est dans `~/.local/share/orchestratix/orchestratix.db` (modifiable avec `--base` ou `ORCHESTRATIX_DB`).

### Journal et délais

Les commandes écrivent sur la sortie d'erreur ce que font les agents et le modèle : attente du premier mot (chargement du modèle, lecture du prompt), puis le nombre de tokens écrits et la vitesse toutes les 20 secondes. `ORCHESTRATIX_LOG=debug` en affiche plus, `ORCHESTRATIX_LOG=warn` moins.

Un appel au modèle n'attend jamais sans fin : 15 minutes au plus pour le premier mot, 2 minutes de silence au plus ensuite, et une longueur de réponse plafonnée par agent (8 192 tokens pour le développeur, 6 144 pour le testeur, 4 096 pour le chef de projet, 2 048 pour le relecteur). Un appel qui dépasse échoue avec la raison, et le ticket passe « Bloqué » pour le chef de projet.

Un petit modèle peut se mettre à répéter le même texte sans fin. Orchestratix surveille la réponse pendant qu'elle s'écrit et la coupe dès qu'un même passage revient en boucle (ou qu'elle n'est plus faite que d'espaces), sans attendre la longueur maximale. Au nouvel essai, la réponse cassée n'est pas renvoyée au modèle (il la recopierait) : il reçoit seulement la raison du refus et un conseil (« moins de fichiers, plus courts »), avec une température un peu plus haute pour qu'il prenne un autre chemin. Les requêtes vers Forgejo sont coupées au bout de 2 minutes.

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
