# Banc d'essai des modèles

`comparer-modeles.py` fait passer à plusieurs modèles, ou à plusieurs réglages d'un même modèle, les mêmes épreuves, proches du travail des agents d'Orchestratix. Il appelle Ollama comme Orchestratix : la réflexion a son propre budget, ajouté à celui de la réponse.

```sh
python3 benchmark/comparer-modeles.py                    # toutes les variantes par défaut (une nuit)
python3 benchmark/comparer-modeles.py --repetitions 1    # deux fois plus rapide, moins fiable
python3 benchmark/comparer-modeles.py qwen3.6:35b-a3b qwen3.6:35b-a3b@reflexion=8192 gpt-oss:20b
```

## Épreuves (notées de 0 à 1)

| Épreuve | Ce qui est demandé | Ce qui est noté |
|---|---|---|
| json | Découper un objectif de casse-briques en 2 à 8 tickets, avec un schéma JSON imposé | JSON valide, forme des tickets, notions couvertes (raquette, balle, briques, score, vies) |
| code | Écrire deux fonctions Python (`rebond`, `calcul_score`) | 16 tests cachés, exécutés avec `python3 -I` dans un dossier temporaire, en 30 s au plus |
| relecture | Relire du GDScript : un bug planté (`vies < 0`), puis du code juste | Refuser le bug en le nommant, approuver le code juste |
| vitesse | Résumer un prompt d'environ 6 000 tokens | Vitesse de lecture du prompt |

La **qualité** est la moyenne de json, code et relecture. Le tableau donne aussi le temps de chargement à froid, la vitesse de lecture, la vitesse d'écriture (réflexion comprise) et la part du modèle sur la carte graphique.

## Variantes

Une variante est un nom de modèle Ollama, suivi si besoin de `@réglage=valeur,…` :

- `reflexion=N` : tokens de réflexion (0 pour une réponse directe ; par défaut `ORCHESTRATIX_REFLEXION` ou 4096) ;
- `ctx=N` : fenêtre de contexte de base, 16 384 par défaut ;
- toute autre option d'Ollama est passée telle quelle, par exemple `draft_num_predict=0` ou `num_batch=1024`.

La liste par défaut est en tête du script : Qwen3.6 Q4 avec trois budgets de réflexion, Qwen3.6 Q5 (Unsloth), Qwen4 avec et sans prédiction multi-tokens, gpt-oss 20B, Qwen3-Coder 30B et GLM-4.7 Flash.

## Disque et pannes

- Un modèle absent est téléchargé, testé dans toutes ses variantes, puis supprimé (`--garder` pour le conserver). Les modèles déjà installés ne sont jamais supprimés. Il faut environ 40 Go libres pour le plus gros (Qwen4).
- Un modèle qui ne marche pas ne bloque pas le banc. Un téléchargement refusé (nom inconnu, disque plein, Ollama trop ancien), un chargement impossible (mémoire insuffisante) ou deux erreurs de suite (plantage, délai dépassé) marquent la variante **en échec**. Le banc attend alors qu'Ollama réponde à nouveau, puis passe à la suivante.
- Les résultats sont enregistrés dans `benchmark/resultats/` (Markdown et JSON) après chaque variante : rien n'est perdu si le banc s'arrête en route.
