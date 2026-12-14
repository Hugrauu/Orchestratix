---
nom: godot4-gdscript
description: Écrire, tester et relire du GDScript pour Godot 4 (pas de syntaxe Godot 3)
roles: chef-de-projet, architecte, responsable-dev, developpeur, relecteur, testeur-dev, testeur
projet: godot
---
C'est un projet Godot 4 en GDScript : scènes (.tscn) et scripts (.gd) écrits à la main.

- Syntaxe Godot 4 uniquement : @export, @onready, signal.emit(), await, super(), types statiques \
(var vitesse: float = 200.0, func _ready() -> void), CharacterBody2D avec velocity et \
move_and_slide() sans argument.
- Syntaxe Godot 3 interdite, et bloquante en relecture : export ou onready sans @, yield, \
emit_signal avec une chaîne, move_and_slide avec des arguments, KinematicBody2D.
- Un fichier .gd EST une classe : « class_name Nom » en tête du fichier suffit à la déclarer, et \
ses fonctions sont les méthodes de cette classe. Ne jamais ajouter « class Nom: » en plus.
- Organisation : scènes dans scenes/, scripts dans scripts/, tests GUT dans test/ (test/test_*.gd).
