---
nom: tests-gut
description: Écrire des tests GUT pour Godot 4
roles: testeur-dev
projet: godot
etapes: tests
---
- Chaque fichier commence par « extends GutTest » ; chaque test est une fonction « func test_…() -> void: ».
- Charge les scripts du jeu avec preload("res://chemin.gd") ou par leur class_name. Pour un nœud, crée-le avec .new() et ajoute-le avec add_child_autofree() (pour une scène : load("res://….tscn").instantiate()).
- Assertions de GUT : assert_eq, assert_ne, assert_true, assert_false, assert_null, assert_not_null, assert_almost_eq (nombres à virgule), assert_has.
- Signaux : watch_signals(objet) puis assert_signal_emitted(objet, "nom") ou assert_signal_emit_count.
- Teste la logique (valeurs, signaux, fonctions), pas l'affichage : les tests tournent sans écran. Pour la physique, appelle directement les fonctions plutôt que d'attendre des images.
