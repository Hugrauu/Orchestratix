---
nom: prevision-deploiement
description: Chiffrer la consommation prévue du logiciel (mémoire, CPU, GPU, disque)
roles: architecte
etapes: architecture
---
- Un tableau : ressource, prévision chiffrée avec son unité, hypothèse de calcul. Lignes : mémoire vive, CPU, GPU (mémoire vidéo), disque (taille installée), et la cible de fluidité ou de temps de réponse.
- Donne un ordre de grandeur réaliste et une marge, par exemple « 150 Mo (marge 300 Mo) », plutôt qu'un chiffre précis invérifiable.
- Écris les hypothèses : résolution, nombre d'objets à l'écran, taille des ressources (images, sons), machine visée.
- Chaque chiffre doit pouvoir être mesuré par le testeur (analyse « A ») : dis comment, par exemple le moniteur de Godot ou la taille de l'export.
