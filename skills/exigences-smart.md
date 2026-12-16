---
nom: exigences-smart
description: Écrire et juger des exigences SMART, vérifiables par un test
roles: chef-de-projet, responsable-qualite
etapes: exigences, reecriture, smart
---
Une bonne exigence :
- décrit UN comportement observable du logiciel, au présent : « La balle rebondit sur la raquette. » ;
- a 1 à 3 scénarios QUAND/ALORS qui se vérifient par oui ou non, avec une valeur : QUAND « la balle touche le bord de la raquette » ALORS « elle repart avec un angle entre -60° et +60° selon le point d'impact » ; chaque scénario deviendra un test ;
- est rangée dans une capacité courte et stable (« balle », « score », « menu ») : les exigences d'une même partie du jeu gardent le même nom ;
- n'utilise jamais de mot vague : rapide, fluide, intuitif, agréable, joli, simple, etc. Remplace-le par une valeur (« 60 images par seconde », « 2 clics au plus ») ;
- ne décrit pas la solution technique (pas de nom de classe ni de fichier) ;
- est rattachée à une version : v1.0 = le strict minimum jouable, les versions suivantes ajoutent.

Exemples :
- Mauvais : « Le jeu doit être rapide. » Bon : « Une partie démarre moins de 2 s après le lancement. »
- Mauvais : « Gérer les vies. » Bon : « Le joueur commence avec 3 vies et en perd une quand la balle sort par le bas. », capacité « vies », scénario QUAND « la balle sort par le bas » ALORS « le compteur passe de 3 à 2 ».

En relecture (qualité) : refuse seulement un vrai défaut (vague, deux comportements, scénario invérifiable) et dis comment le corriger en une phrase.
