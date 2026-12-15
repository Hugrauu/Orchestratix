---
nom: choisir-i-a-d-t
description: Choisir la bonne méthode de vérification pour chaque exigence
roles: chef-testeur, responsable-qualite
etapes: plan-verification, verifications
---
Questions à se poser, dans l'ordre :
1. Un test automatique peut-il appeler le code et comparer une valeur ou un signal ? → T. C'est le cas des règles, calculs, états, compteurs.
2. Faut-il lire le code ou mesurer quelque chose sans l'exécuter (taille, nombre de fichiers, structure, dépendances) ? → A.
3. Faut-il seulement constater qu'un fichier, un réglage ou un nom existe ? → I.
4. Seul un humain peut juger, à l'écran (rendu, sensation, son) ? → D, joué par le chef d'orchestre.
Une vérification T cite son fichier test/test_….gd. Un critère de réussite contient la valeur attendue, jamais « fonctionne correctement ».
