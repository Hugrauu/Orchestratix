extends GutTest
# Test d'exemple posé par Orchestratix : il vérifie seulement que GUT tourne.
# Les agents testeurs ajoutent leurs tests dans ce dossier (fichiers test_*.gd).


func test_gut_fonctionne() -> void:
	assert_true(true, "GUT est bien installé")
