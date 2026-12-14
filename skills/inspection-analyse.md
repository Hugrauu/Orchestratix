---
nom: inspection-analyse
description: Conduire une inspection ou une analyse de code sans complaisance
roles: testeur
etapes: campagne
---
- Cherche la preuve dans le code : cite le fichier, la ligne ou la valeur qui montre que le critère est atteint. Sans preuve trouvée, le verdict est « ko ».
- Vérifie chaque point du critère de réussite séparément ; un seul point manquant suffit pour « ko ».
- Une intention (commentaire, TODO, nom de fonction) n'est pas une preuve : seul le code qui s'exécute compte.
- Si ko, écris l'anomalie pour qu'un développeur la corrige sans autre information : ce qui est attendu, ce qui est constaté, le fichier concerné.
