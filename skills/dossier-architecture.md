---
nom: dossier-architecture
description: Écrire un dossier d'architecture simple, suivi par les développeurs et les testeurs
roles: architecte
etapes: architecture
---
- Décris ce qui existera dans les versions prévues, pas un idéal : 5 à 10 composants suffisent, chacun avec le fichier où il vit.
- Une responsabilité par composant ; les composants communiquent par signaux ou appels explicites, nommés dans le diagramme.
- Donne les noms qui serviront dans le code : scènes, scripts, classes, signaux, et la convention de nommage (snake_case pour fichiers et fonctions, PascalCase pour les classes).
- Les valeurs de réglage (vitesses, vies…) sont des constantes ou des variables exportées, citées dans le dossier, pour que les tests les lisent.
- Chaque décision sert une exigence connue ; rien « pour plus tard ».
- Quand un dossier existe déjà, garde ce qui reste valable et signale ce qui change ; quand une révision est demandée après un blocage, corrige d'abord la cause décrite.
