---
nom: relecture-architecture
description: Relire le dossier d'architecture avant qu'il parte chez le chef d'orchestre
roles: chef-de-projet
etapes: revue-architecture
---
- Prends les exigences une par une : chacune est servie par au moins un composant nommé, dans la traçabilité et dans les diagrammes.
- La solution reste à la taille des versions prévues ; refuse un composant qui ne sert aucune exigence.
- Les diagrammes se recoupent : les classes de la séquence existent dans le diagramme de classes, les événements des états sont émis quelque part.
- La prévision de déploiement est chiffrée, avec ses hypothèses, et tient sur la machine visée.
- Une remarque = une correction précise (« ajoute l'état Pause entre EnJeu et Accueil »), jamais « à améliorer ».
