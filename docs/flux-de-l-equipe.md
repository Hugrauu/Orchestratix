# Le flux de l'équipe

Ce document décrit comment l'équipe d'agents mène un projet, de l'objectif donné par le chef d'orchestre (vous) jusqu'à la version livrée : qui parle à qui, dans quel ordre, et ce que chaque poste produit.

## Le principe

- **Le chef de projet orchestre tout.** Après chaque action d'un agent, il reprend la main et choisit l'étape suivante d'après l'état des tickets : ranger la forge, reprendre un ticket bloqué, cadrer un objectif, écrire des tests, coder, relire, fusionner…
- **Un seul appel de modèle à la fois** : les agents passent l'un après l'autre par la carte graphique (la « salle GPU » de l'open space).
- **Tout passe par Forgejo** : chaque agent y a son compte. Les tickets, les pull requests, les commentaires et les questions au chef d'orchestre y laissent une trace.
- **Rien ne bloque** : un ticket bloqué est toujours repris automatiquement (réécrit, redécoupé, ou remis à plat), sans attendre le chef d'orchestre.
- **Le chef d'orchestre n'intervient qu'à quatre moments** : répondre aux questions, valider le cahier des charges, valider les dossiers (game design, architecture) et faire la recette. Chaque fois, c'est un ticket Forgejo qui lui est assigné (étiquette `question` ou `validation`) : il répond en commentaire, « OK » pour valider, et tout reste tracé.

## Vue d'ensemble

```mermaid
flowchart TD
    CO([Chef d'orchestre]) -->|objectif| CP[Chef de projet : cadrage]
    CP <-->|questions / réponses<br/>tickets « question »| CO
    CP -->|jeu| GD[Game designer : docs/game-design.md]
    GD -->|PR relue par le chef de projet| CO
    CP --> EX[Exigences SMART + scénarios<br/>openspec/changes/…]
    EX -->|relecture SMART| RQ[Responsable qualité]
    RQ --> CO2{{Chef d'orchestre valide<br/>le cahier des charges}}
    CO2 --> V[Chef de projet : versions<br/>tickets globaux « vX.Y »]
    V --> AR[Architecte : docs/architecture.md]
    AR -->|PR relue par le chef de projet| CO3{{Chef d'orchestre valide<br/>l'architecture}}
    CO2 --> CT[Chef testeur : plan de vérification I/A/D/T]
    CT -->|relecture| RQ
    CO3 --> RD[Responsable dev : tâches liées aux exigences<br/>openspec/changes/vX.Y/tasks.md]
    RD --> TDD
    subgraph TDD [Boucle TDD, par tâche]
        TD[Testeur dev : tests GUT d'abord] --> DEV[Développeur : code + PR]
        DEV --> CI[CI Forgejo] --> REL[Relecteur]
        REL -->|changements demandés| DEV
        REL -->|approuvée| INT[Responsable release : fusion]
    end
    TDD --> CAMP[Testeur : campagne de vérification<br/>docs/matrice-de-conformite.md]
    CAMP -->|anomalies| RD
    CAMP --> REC{{Chef d'orchestre :<br/>recette, démonstrations D}}
    REC --> LIV[Responsable release : tag, release Forgejo<br/>docs/journal-des-versions.md<br/>archivage OpenSpec → openspec/specs/]
```

## Les étapes en détail

### 1. Cadrage (chef de projet, chef d'orchestre)

```mermaid
sequenceDiagram
    actor CO as Chef d'orchestre
    participant CP as Chef de projet
    participant FJ as Forgejo
    participant GD as Game designer
    participant RQ as Responsable qualité
    CO->>CP: objectif (« Un casse-briques avec 3 vies »)
    loop tant que des points restent flous
        CP->>FJ: ticket « question » assigné au chef d'orchestre
        CO->>FJ: réponse en commentaire
        FJ->>CP: réponse importée à la synchronisation
    end
    opt projet de jeu
        GD->>FJ: ses propres questions, puis PR docs/game-design.md
        CP->>FJ: relecture de la PR
        CP->>FJ: ticket « validation » assigné au chef d'orchestre
        CO->>FJ: « OK » (la PR est fusionnée) ou remarques (réécriture)
    end
    CP->>RQ: exigences du cahier des charges
    RQ->>CP: relecture SMART (refus motivé → réécriture)
    CP->>FJ: ticket « validation » du cahier des charges
    CO->>FJ: « OK » ou remarques (EXG-… à reprendre)
```

Le chef de projet pose ses questions en autant de tours qu'il le faut, jusqu'à 20 questions par objectif (réglage `equipe.questions_cadrage`, 0 : sans limite) ; au-delà, il écrit les exigences avec les réponses reçues. Chaque question devient un ticket Forgejo avec l'étiquette `question`, assigné au chef d'orchestre ; fermer une question sans répondre laisse l'agent faire au mieux. Chaque exigence a un énoncé, une capacité (la partie du logiciel : « balle », « score »…), une priorité, une version et 1 à 3 scénarios QUAND/ALORS qui deviendront des tests. Une fois les exigences validées, le chef de projet les range en versions : un ticket global « [vX.Y] … » par version.

### Le cahier des charges au format OpenSpec

Orchestratix écrit le cahier des charges dans le dépôt du projet au format d'[OpenSpec](https://github.com/Fission-AI/OpenSpec), sans dépendre de l'outil (aucune installation, rien ne sort de la machine) :

| Dossier | Contenu | Quand il change |
|---|---|---|
| `openspec/specs/<capacité>/spec.md` | Exigences **livrées**, avec leurs scénarios : la source de vérité du comportement | À l'archivage d'une version |
| `openspec/changes/a-planifier/` | Exigences pas encore rangées dans une version (cadrage), ou modifiées après leur livraison | À chaque publication |
| `openspec/changes/vX.Y/` | `proposal.md` (tickets globaux, périmètre, état des exigences), `tasks.md` (tâches du responsable dev, cochées à la fusion), `specs/<capacité>/spec.md` (deltas `ADDED`, `MODIFIED`, `REMOVED` par rapport aux specs livrées) | À chaque publication |
| `openspec/changes/archive/<date>-vX.Y/` | Changement livré, gardé tel quel | Une fois, à la livraison |

Les deltas sont calculés sans modèle, en comparant la base d'Orchestratix aux specs livrées : une évolution ne réécrit que ce qu'elle ajoute, modifie ou retire. Le dossier d'architecture reste `docs/architecture.md` : il couvre toutes les versions d'un objectif, et chaque proposition y renvoie. Les mots-clés de structure restent en anglais (`### Requirement:`, `#### Scenario:`, `WHEN`, `THEN`) comme dans OpenSpec, ce qui permet de relire le projet avec la CLI OpenSpec si on le souhaite.

### 2. Architecture (architecte, chef de projet, chef d'orchestre)

L'architecte peut d'abord poser ses questions techniques (trois tours au plus, le chef de projet y répond ou les transmet), puis propose `docs/architecture.md` en pull request. Le chef de projet la relit ; après deux refus, la proposition suivante passe directement au chef d'orchestre. Le chef d'orchestre décide dans le ticket de validation qui lui est assigné : « OK » en commentaire (Orchestratix fusionne la PR), ou ses remarques (l'architecte réécrit sur la même PR, puis un nouveau ticket arrive). Rien n'est découpé avant cette validation. Le dossier peut être révisé plus tard, quand un ticket reste bloqué ou qu'une vérification échoue trois fois.

### 3. Plan de vérification (chef testeur, responsable qualité)

En parallèle, le chef testeur choisit pour chaque exigence une méthode de vérification : **I**nspection, **A**nalyse, **D**émonstration (jouée par le chef d'orchestre à la recette) ou **T**est automatique. Le responsable qualité relit ce plan.

### 4. Réalisation (équipe de développement)

```mermaid
sequenceDiagram
    participant RD as Responsable dev
    participant TD as Testeur dev
    participant DEV as Développeur
    participant CI as CI Forgejo
    participant REL as Relecteur
    participant RR as Responsable release
    RD->>RD: découpe le ticket global en tâches liées aux exigences
    TD->>CI: tests GUT sur la branche orchestratix/ticket-N-k
    DEV->>CI: code sur la même branche, ouvre la PR
    CI-->>TD: verdict (vert, critères cochés, ou rouge, retour au développeur)
    REL->>DEV: changements demandés (retour au développeur)
    REL->>RR: PR approuvée
    RR->>RR: fusion dans main
```

Tout agent peut poser une question pendant le travail, en deux tours au plus par ticket : son ticket attend la réponse pendant que l'équipe continue le reste. Le chef de projet y répond, et ne transmet au chef d'orchestre que les vrais choix de produit, jamais une demande de fichier. Une question transmise devient un ticket « question », qui porte le poste de l'agent en tête de titre (« [Testeur] … ») et les liens vers les fichiers concernés (PR ou branche du ticket, dossiers de l'objectif, exigences). En dev et en test, une question signale une spécification à améliorer et compte dans les métriques.

### 5. Vérification (testeur)

Le testeur dev écrit au moins un test par scénario QUAND/ALORS. Quand toutes les tâches d'un ticket global sont fusionnées, le testeur mène la campagne : les **T** passent si la CI est verte et qu'un test cite l'exigence (`# EXG-…`), les **I** et **A** reçoivent un verdict du modèle, les **D** attendent la recette. Un échec ouvre une anomalie (`[TST-…]`), traitée en priorité par l'équipe de développement.

### 6. Recette et livraison (chef d'orchestre, responsable release)

Quand une version est prête (audit qualité réussi), un ticket de validation « Recette de la version vX.Y » est assigné au chef d'orchestre avec les démonstrations à jouer. Une ligne `TST-… KO : …` par démonstration ratée ouvre une anomalie ; son « OK » fait livrer la version : le responsable release crée le tag, la release Forgejo, met à jour le journal des versions et archive le changement OpenSpec de la version : ses deltas rejoignent `openspec/specs/` et son dossier passe dans `openspec/changes/archive/`.

### En roue libre (chef de projet)

Quand `equipe.roue_libre` est activé (`orchestratix roue-libre oui`), aucune étape n'attend le chef d'orchestre : le chef de projet écrit les exigences sans poser de question, répond à toute l'équipe, valide les dossiers et le cahier des charges, et fait livrer les versions prêtes. Les démonstrations ne sont pas jouées, ce que dit le journal des versions. Chaque validation laisse un ticket « validation » déjà fermé. Les contrôles de l'équipe (relecture SMART, relecture du plan, CI, relecture de code, audit) restent tous en place.

### En continu (responsable qualité, chef de projet)

- Le responsable qualité range la forge (branches et PR abandonnées) et cherche des failles évidentes dans le code ; une faille ouvre une anomalie `[SÉCU]`.
- Le chef de projet reprend chaque ticket bloqué : relance depuis `main` en cas de conflit, réécriture du ticket, redécoupage en 2 à 4 tickets, ou remise à plat complète.

## Les livrables de chaque poste

| Poste | Équipe | Livrables |
|---|---|---|
| Chef de projet | Direction | Questions de cadrage, cahier des charges (exigences et scénarios, publiés dans `openspec/`), tickets globaux par version, relecture des dossiers, reprise des tickets bloqués, métriques |
| Architecte logiciel | Direction | Dossier d'architecture `docs/architecture.md` : diagrammes de classes, de séquence et d'état (Mermaid), prévision de déploiement (mémoire, CPU, GPU, disque) |
| Game designer | Game design | Document de game design `docs/game-design.md` : concept, boucle de jeu, contrôles, mécaniques, progression, tableau d'équilibrage chiffré, ressenti à vérifier |
| Responsable dev | Développement | Tâches liées aux exigences, découpées à partir de l'architecture |
| Testeur dev | Développement | Tests GUT écrits avant le code, suivi du verdict de la CI |
| Développeur | Développement | Code sur la branche du ticket et pull request |
| Relecteur | Développement | Relecture de chaque PR : approbation ou changements demandés |
| Chef testeur | Test | Plan de vérification I/A/D/T (`docs/plan-de-verification.md`) |
| Testeur | Test | Campagnes de vérification, matrice de conformité (`docs/matrice-de-conformite.md`), anomalies `[TST-…]` |
| Responsable qualité | Qualité | Relecture SMART des exigences et du plan de vérification, ménage de la forge, anomalies `[SÉCU]`, audit avant livraison |
| Responsable release | Qualité | Fusion des PR approuvées, tag et release Forgejo, journal des versions (`docs/journal-des-versions.md`), archivage OpenSpec de la version |
| **Chef d'orchestre** (vous) | — | Objectif, réponses aux questions, validation du cahier des charges et des dossiers, recette |

Les documents de `docs/` et `openspec/` sont écrits dans le dépôt du projet (pas dans celui d'Orchestratix) et régénérés à chaque publication : l'historique Git du projet sert de gestion de configuration.
