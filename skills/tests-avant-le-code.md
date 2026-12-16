---
nom: tests-avant-le-code
description: Écrire des tests TDD utiles avant le code
roles: testeur-dev
etapes: tests
---
- Un test par scénario QUAND/ALORS des exigences (et par critère d'acceptation), nommé d'après le comportement : test_perd_une_vie_quand_la_balle_sort. Le test prépare la situation QUAND puis vérifie le résultat ALORS.
- Structure de chaque test : préparer, agir, vérifier (une seule idée vérifiée par test).
- Teste les valeurs limites : zéro, le maximum, juste au-dessus.
- Fixe des noms simples et évidents pour ce qui n'existe pas encore, et garde-les cohérents entre tous les tests du ticket : le développeur les reprendra tels quels.
- Les messages d'assertion disent ce qui était attendu, en français.
