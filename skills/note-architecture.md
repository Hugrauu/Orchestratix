---
nom: note-architecture
description: Écrire une note d'architecture courte et utile aux développeurs
roles: responsable-dev
etapes: architecture
---
- Décris ce qui existera dans les premières versions, pas un idéal : 5 à 10 fichiers principaux suffisent.
- Une responsabilité par script ; les nœuds communiquent par signaux plutôt qu'en se cherchant dans l'arbre.
- Donne les noms : scène principale, scripts, signaux, autoloads éventuels, et la convention de nommage (snake_case pour fichiers et fonctions, PascalCase pour class_name).
- Les valeurs de réglage (vitesses, vies…) sont des variables exportées ou des constantes en tête de script, pour que les tests les lisent.
- Pas d'ajout « pour plus tard » : chaque choix sert une exigence connue.
