---
nom: reprise-ticket-bloque
description: Diagnostiquer un ticket bloqué et choisir entre réécrire et découper
roles: chef-de-projet
etapes: deblocage
---
Lis le journal du ticket et cherche la cause, puis choisis :
- Les mêmes remarques de relecture ou les mêmes tests reviennent : le ticket est ambigu. Réécris-le en tranchant l'ambiguïté (noms de fichiers, de fonctions, valeurs attendues) ; reprends les termes des tests déjà écrits.
- Réponses coupées, trop de fichiers, plusieurs comportements dans le même ticket : découpe, un comportement par ticket.
- Le développeur dit que c'est impossible ou dépend d'autre chose : crée d'abord le ticket du prérequis.
Le nouveau ticket doit pouvoir être fait sans relire l'ancien : décris tout ce qu'il faut savoir.
