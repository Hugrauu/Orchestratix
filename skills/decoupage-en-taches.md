---
nom: decoupage-en-taches
description: Découper un ticket global en petites tâches testables (TDD)
roles: responsable-dev
etapes: decoupage
---
- Une tâche = un comportement, testable par le testeur AVANT d'être codé : précise les chemins de scripts (res://scripts/…), les noms de fonctions, de signaux et les valeurs attendues, pour que tests et code se rejoignent.
- 1 à 3 fichiers par tâche. Si une tâche touche plus de fichiers, découpe-la.
- La première tâche d'un projet vide crée la scène principale et un script minimal, déjà jouable.
- Ne crée jamais de tâche « écrire les tests » ni « relire » : l'équipe le fait pour chaque tâche.
- Les critères d'acceptation sont des phrases vérifiables : « vies vaut 2 après la perte d'une balle », pas « les vies fonctionnent ».
