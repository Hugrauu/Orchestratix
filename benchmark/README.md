# Banc d'essai des modèles

`comparer-modeles.py` fait passer à plusieurs modèles, ou à plusieurs réglages d'un même modèle, les mêmes épreuves, proches du travail des agents d'Orchestratix. Il appelle Ollama comme Orchestratix : la réflexion a son propre budget, ajouté à celui de la réponse.

```sh
python3 benchmark/comparer-modeles.py                    # les finalistes (environ 1 h 30)
python3 benchmark/comparer-modeles.py --repetitions 1    # deux fois plus rapide, moins fiable
python3 benchmark/comparer-modeles.py qwen3.6:35b-a3b qwen3.6:35b-a3b@reflexion=8192 gpt-oss:20b
```

## Épreuves (notées de 0 à 1)

| Épreuve | Ce qui est demandé | Ce qui est noté |
|---|---|---|
| json | Découper un objectif de casse-briques en 2 à 8 tickets, avec un schéma JSON imposé | JSON valide, forme des tickets, notions couvertes (raquette, balle, briques, score, vies) |
| code | Écrire deux fonctions Python (`rebond`, `calcul_score`) | 16 tests cachés |
| planification | Écrire `planifier(tickets)` : ordre selon les dépendances et la priorité, erreurs sur cycle, dépendance absente ou doublon | 12 tests cachés, plus difficiles |
| gdscript | Les deux fonctions de « code », en GDScript pour Godot 4 | 15 tests exécutés par Godot (`--headless`) ; épreuve sautée si Godot est absent |
| relecture | Relire trois GDScript : un bug de vies, un déplacement qui oublie `delta`, et du code juste | Refuser chaque bug en le nommant, approuver le code juste |
| vitesse | Résumer un prompt d'environ 10 000 tokens | Vitesse de lecture du prompt |

Le code Python s'exécute avec `python3 -I` dans un dossier temporaire, en 30 s au plus. Les tests ratés sont nommés dans les détails, avec la valeur obtenue et la valeur attendue : on voit si le modèle se trompe vraiment ou s'il a lu l'énoncé autrement.

Pour l'épreuve gdscript, `./installer.sh` installe Godot et la commande `godot`, que le script trouve tout seul. Il cherche dans l'ordre : la variable `GODOT`, les commandes `godot` et `godot4`, puis `~/.local/share/godot/`.

Chaque appel commence par un marqueur unique, pour qu'Ollama ne réutilise pas le prompt déjà lu à l'essai précédent : la vitesse de lecture reste honnête.

La **qualité** est la moyenne des épreuves passées, sans la vitesse. Le tableau donne aussi le temps de chargement à froid, la vitesse de lecture, la vitesse d'écriture (réflexion comprise) et la part du modèle sur la carte graphique.

## Variantes

Une variante est un nom de modèle Ollama, suivi si besoin de `@réglage=valeur,…` :

- `reflexion=N` : tokens de réflexion (0 pour une réponse directe ; par défaut `modeles.reflexion` de `~/.config/orchestratix/config.toml`) ;
- `ctx=N` : fenêtre de contexte de base, 16 384 par défaut ;
- toute autre option d'Ollama est passée telle quelle, par exemple `draft_num_predict=0` ou `num_batch=1024`.

La liste par défaut est en tête du script. Ce sont les finalistes du premier banc (13/12/2026) : Qwen3.6 avec et sans réflexion, gpt-oss 20B et Qwen3-Coder 30B. Au premier banc, Qwen3.6 en Q5 et Qwen4 étaient trop lents (10 et 3 à 15 tokens/s), et GLM-4.7 Flash ratait les bugs en relecture.

## Disque et pannes

- Un modèle absent est téléchargé, testé dans toutes ses variantes, puis supprimé (`--garder` pour le conserver). Les modèles déjà installés ne sont jamais supprimés. Il faut environ 40 Go libres pour le plus gros (Qwen4).
- Un modèle qui ne marche pas ne bloque pas le banc. Un téléchargement refusé (nom inconnu, disque plein, Ollama trop ancien), un chargement impossible (mémoire insuffisante) ou deux erreurs de suite (plantage, délai dépassé) marquent la variante **en échec**. Le banc attend alors qu'Ollama réponde à nouveau, puis passe à la suivante.
- Les résultats sont enregistrés dans `~/.local/share/orchestratix/benchmark/` (Markdown et JSON), hors du dépôt pour ne pas bloquer le bouton « Mettre à jour », après chaque variante : rien n'est perdu si le banc s'arrête en route.

## Mettre plus d'experts sur la carte graphique

Par défaut, llama.cpp (lancé par Ollama) garde environ 1 Go de marge sur la carte. Pour les modèles qui ont une partie « vision » (Qwen3.6, Qwen4), Ollama réserve en plus la place de cette partie. Réduire la marge met plus d'experts en VRAM. C'est un réglage de tout le serveur Ollama, à tester à la main :

```sh
sudo systemctl edit ollama        # ajouter les deux lignes ci-dessous, puis enregistrer
#   [Service]
#   Environment="LLAMA_ARG_FIT_TARGET=256"
sudo systemctl restart ollama
python3 benchmark/comparer-modeles.py NOM_DU_MODELE --repetitions 1
```

La valeur est la marge en Mio. Si le modèle ne se charge plus, ou si l'écran se fige, remontez-la (512, puis 1024) ou supprimez la ligne.
