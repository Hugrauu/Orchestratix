---
nom: grille-de-relecture
description: Relire une PR avec une grille fixe, bloquer seulement les vrais défauts
roles: relecteur
etapes: relecture
---
Passe la PR à cette grille, dans l'ordre :
1. Chaque critère d'acceptation est-il réalisé par le diff ?
2. Bugs : variable non initialisée, division par zéro, nœud null, signal jamais connecté, condition inversée.
3. Régression : une fonction existante changée sans raison, un fichier supprimé, un test modifié par le développeur.
4. Sécurité : exécution de commandes, accès à des fichiers hors du projet, réseau, secrets dans le code.
5. Fichiers sans rapport avec le ticket.
Bloque seulement pour 1 à 5. Le nommage, le style, un commentaire manquant ou une meilleure façon de faire sont des remarques non bloquantes.
Si la CI est verte, ne remets pas en cause ce que les tests prouvent déjà.
