---
nom: diagrammes-mermaid
description: Écrire des diagrammes UML Mermaid valides (classes, séquence, états)
roles: architecte
etapes: architecture
---
- Chaque diagramme est dans son propre bloc ```mermaid, fermé par ```.
- Identifiants sans espaces, accents ni parenthèses : `Raquette`, `GestionScore`, `EnJeu`.
- Classes : `classDiagram`, puis `class Balle { +vitesse: float +rebondir() }` ; relations `A --> B` (utilise), `A *-- B` (contient), `A <|-- B` (hérite).
- Séquence : `sequenceDiagram`, `participant Joueur`, messages `Joueur->>Raquette: deplacer(gauche)`, réponses `-->>`. Un scénario par diagramme, 10 messages au plus.
- États : `stateDiagram-v2`, `[*] --> Accueil`, `Accueil --> EnJeu: espace`, `EnJeu --> [*]`. Chaque transition porte l'événement qui la déclenche.
- Les noms des diagrammes sont ceux des fichiers et classes du dossier : les développeurs les recopient.
