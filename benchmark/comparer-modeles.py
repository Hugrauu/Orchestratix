#!/usr/bin/env python3
"""Banc d'essai des modèles locaux pour Orchestratix.

Pour chaque modèle : téléchargement si besoin, épreuves proches du travail
des agents, mesures de vitesse et de mémoire, puis suppression du modèle
s'il a été téléchargé pour l'occasion (le SSD est petit). Les résultats
vont dans un tableau Markdown et un fichier JSON.

    python3 benchmark/comparer-modeles.py
    python3 benchmark/comparer-modeles.py qwen3.6:35b-a3b qwen4:35b-a3b@reflexion=8192 --repetitions 3

Voir benchmark/README.md.

Épreuves (notées de 0 à 1) :
  json       découper un objectif en tickets, réponse imposée par un schéma
  code       deux fonctions Python vérifiées par des tests cachés
  relecture  repérer un bug planté dans du GDScript, approuver du code juste
  vitesse    lecture d'un long prompt (~6 000 tokens) et écriture

Le code écrit par les modèles s'exécute dans un sous-processus Python isolé
(-I), dans un dossier temporaire, avec une limite de temps.
Seule la bibliothèque standard de Python est utilisée.
"""

from __future__ import annotations

import argparse
import datetime as dt
import http.client
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

# Variante = modèle, suivi éventuellement de « @réglage=valeur,… ». Réglages :
#   reflexion=N   tokens de réflexion (0 : réponse directe)
#   ctx=N         fenêtre de contexte de base (avant réflexion)
#   autre=N       option Ollama passée telle quelle (draft_num_predict, num_batch…)
# Les variantes d'un même modèle se suivent : il n'est téléchargé qu'une fois.
MODELES_PAR_DEFAUT = [
    # Le modèle actuel, avec trois budgets de réflexion.
    "qwen3.6:35b-a3b@reflexion=0",
    "qwen3.6:35b-a3b",
    "qwen3.6:35b-a3b@reflexion=8192",
    # Même modèle, quantification plus fine (26,6 Go).
    "hf.co/unsloth/Qwen3.6-35B-A3B-GGUF:UD-Q5_K_XL",
    # Le plus récent (36 Go, Ollama >= 0.40.21), avec et sans prédiction multi-tokens.
    "qwen4:35b-a3b",
    "qwen4:35b-a3b@draft_num_predict=0",
    # Replis plus légers.
    "gpt-oss:20b",
    "qwen3-coder:30b",
    "glm-4.7-flash",
]
CONTEXTE = 16_384
# Après autant d'erreurs de suite, le modèle est déclaré en échec et on passe au suivant.
MAX_ERREURS = 2
TEMPERATURE = 0.2

# ---------------------------------------------------------------- Ollama


class ErreurOllama(Exception):
    pass


class Ollama:
    def __init__(self, url: str, reflexion: int, delai: int):
        self.url = url.rstrip("/")
        self.reflexion = reflexion
        self.contexte = CONTEXTE
        self.options: dict = {}
        self.delai = delai
        self.sans_reflexion: set[str] = set()

    def requete(self, chemin: str, corps: dict | None = None, delai: int | None = None):
        donnees = None if corps is None else json.dumps(corps).encode()
        req = urllib.request.Request(
            self.url + chemin,
            data=donnees,
            headers={"Content-Type": "application/json"},
            method="GET" if corps is None else "POST",
        )
        try:
            with urllib.request.urlopen(req, timeout=delai or self.delai) as r:
                return json.loads(r.read() or b"{}")
        except urllib.error.HTTPError as e:
            texte = e.read().decode(errors="replace")
            try:
                texte = json.loads(texte).get("error", texte)
            except ValueError:
                pass
            raise ErreurOllama(f"{e.code} : {texte}") from None
        except (urllib.error.URLError, OSError, http.client.HTTPException, ValueError) as e:
            # Connexion coupée (Ollama planté ou relancé), délai dépassé,
            # réponse illisible : tout devient une erreur du modèle testé.
            raise ErreurOllama(f"{type(e).__name__} : {e}") from None

    def attendre(self, secondes: int = 120) -> bool:
        """Après un plantage, attend qu'Ollama réponde de nouveau (systemd le relance)."""
        fin = time.monotonic() + secondes
        while time.monotonic() < fin:
            try:
                self.requete("/api/version", delai=5)
                return True
            except ErreurOllama:
                time.sleep(3)
        return False

    def installes(self) -> dict[str, int]:
        return {m["name"]: m.get("size", 0) for m in self.requete("/api/tags").get("models", [])}

    def charges(self) -> list[dict]:
        return self.requete("/api/ps").get("models", [])

    def decharger(self, modele: str) -> None:
        try:
            self.requete("/api/chat", {"model": modele, "messages": [], "keep_alive": 0}, delai=120)
        except ErreurOllama:
            pass

    def chat(self, modele: str, messages: list[dict], max_tokens: int, schema=None, contexte=None):
        """Un appel comme ceux d'Orchestratix : réflexion avec son budget ajouté."""
        pense = self.reflexion > 0 and modele not in self.sans_reflexion
        extra = self.reflexion if pense else 0
        contexte = contexte or self.contexte
        corps = {
            "model": modele,
            "messages": messages,
            "stream": False,
            "think": pense,
            "keep_alive": "10m",
            "options": {
                "temperature": TEMPERATURE,
                "num_ctx": contexte + extra,
                "num_predict": max_tokens + extra,
                **self.options,
            },
        }
        if schema is not None:
            corps["format"] = schema
        debut = time.monotonic()
        try:
            r = self.requete("/api/chat", corps)
        except ErreurOllama as e:
            if pense and "does not support thinking" in str(e):
                self.sans_reflexion.add(modele)
                return self.chat(modele, messages, max_tokens, schema, contexte)
            raise
        r["_duree_murale"] = time.monotonic() - debut
        return r


def vitesse(n: int, ns: int) -> float | None:
    return n / (ns / 1e9) if n and ns else None


# ---------------------------------------------------------------- Épreuves

SCHEMA_TICKETS = {
    "type": "object",
    "properties": {
        "tickets": {
            "type": "array",
            "minItems": 2,
            "maxItems": 8,
            "items": {
                "type": "object",
                "properties": {
                    "titre": {"type": "string"},
                    "description": {"type": "string"},
                    "criteres": {"type": "array", "items": {"type": "string"}},
                },
                "required": ["titre", "description", "criteres"],
            },
        }
    },
    "required": ["tickets"],
}


def epreuve_json(o: Ollama, modele: str) -> tuple[float, str, dict]:
    messages = [
        {
            "role": "system",
            "content": "Tu es chef de projet dans une équipe qui développe des jeux Godot 4 en GDScript. "
            "Tu découpes les objectifs en tickets courts, chacun avec des critères d'acceptation vérifiables.",
        },
        {
            "role": "user",
            "content": "Objectif : un casse-briques jouable. Une raquette déplacée au clavier, une balle qui rebondit "
            "sur les murs, la raquette et les briques, des briques qui disparaissent quand on les touche, un score "
            "affiché et trois vies. Découpe cet objectif en 2 à 8 tickets. Réponds en JSON.",
        },
    ]
    r = o.chat(modele, messages, 2048, SCHEMA_TICKETS)
    texte = r.get("message", {}).get("content", "")
    try:
        data = json.loads(texte)
    except ValueError:
        return 0.0, "JSON invalide", r
    tickets = data.get("tickets") if isinstance(data, dict) else None
    if not isinstance(tickets, list):
        return 0.25, "pas de liste « tickets »", r
    note = 0.25
    bons = [
        t
        for t in tickets
        if isinstance(t, dict)
        and str(t.get("titre", "")).strip()
        and isinstance(t.get("criteres"), list)
        and any(str(c).strip() for c in t["criteres"])
    ]
    if 2 <= len(tickets) <= 8 and len(bons) == len(tickets):
        note += 0.25
    tout = json.dumps(tickets, ensure_ascii=False).lower()
    mots = ["raquette", "balle", "brique", "score", "vie"]
    couverts = [m for m in mots if m in tout]
    note += 0.5 * len(couverts) / len(mots)
    manquants = sorted(set(mots) - set(couverts))
    detail = f"{len(tickets)} tickets" + (f", oublie {', '.join(manquants)}" if manquants else "")
    return note, detail, r


CODE_CONSIGNE = """Écris en Python les deux fonctions suivantes, sans rien importer d'autre que la bibliothèque standard.

1. `rebond(x, y, vx, vy, largeur, hauteur)` fait avancer une balle d'un pas dans le rectangle
   [0, largeur] × [0, hauteur] : la nouvelle position est (x + vx, y + vy). Si elle sort par un bord,
   elle est réfléchie par rapport à ce bord (par exemple x = -3 devient 3, x = largeur + 2 devient
   largeur - 2) et la composante de vitesse correspondante change de signe. Une position exactement sur
   un bord ne rebondit pas. Les deux axes sont indépendants. Renvoie le tuple (x, y, vx, vy).

2. `calcul_score(evenements)` reçoit une liste de chaînes et renvoie le score final (entier) :
   - le multiplicateur commence à 1 ;
   - "brique" ajoute 10 × multiplicateur, "brique_dure" ajoute 30 × multiplicateur, puis le
     multiplicateur augmente de 1 (au plus 5) ;
   - "raquette" remet le multiplicateur à 1 ;
   - "vie_perdue" retire 50 points (le score ne descend jamais sous 0) et remet le multiplicateur à 1 ;
   - tout autre événement est ignoré.

Réponds avec un seul bloc ```python contenant les deux fonctions."""

CODE_TESTS = """
import sys
ok = 0
total = 0
def verifie(nom, obtenu, attendu):
    global ok, total
    total += 1
    if obtenu == attendu:
        ok += 1
    else:
        print(f"ÉCHEC {nom} : {obtenu!r} au lieu de {attendu!r}", file=sys.stderr)
def essai(nom, f, *a):
    try:
        return f(*a)
    except Exception as e:
        print(f"ERREUR {nom} : {e!r}", file=sys.stderr)
        return None
verifie("milieu", essai("milieu", rebond, 5, 5, 1, 2, 10, 10), (6, 7, 1, 2))
verifie("gauche", essai("gauche", rebond, 1, 5, -4, 0, 10, 10), (3, 5, 4, 0))
verifie("droite", essai("droite", rebond, 9, 5, 3, 1, 10, 10), (8, 6, -3, 1))
verifie("haut", essai("haut", rebond, 5, 1, 0, -3, 10, 10), (5, 2, 0, 3))
verifie("bas", essai("bas", rebond, 5, 9, 1, 4, 10, 20), (6, 13, 1, 4))
verifie("bas2", essai("bas2", rebond, 5, 18, 1, 4, 10, 20), (6, 18, 1, -4))
verifie("coin", essai("coin", rebond, 9, 9, 2, 3, 10, 10), (9, 8, -2, -3))
verifie("bord", essai("bord", rebond, 8, 5, 2, 0, 10, 10), (10, 5, 2, 0))
verifie("vide", essai("vide", calcul_score, []), 0)
verifie("suite", essai("suite", calcul_score, ["brique", "brique", "brique"]), 60)
verifie("dure", essai("dure", calcul_score, ["brique", "brique_dure"]), 70)
verifie("plafond", essai("plafond", calcul_score, ["brique"] * 7), 10 + 20 + 30 + 40 + 50 + 50 + 50)
verifie("raquette", essai("raquette", calcul_score, ["brique", "brique", "raquette", "brique"]), 40)
verifie("vie", essai("vie", calcul_score, ["brique", "vie_perdue"]), 0)
verifie("vie2", essai("vie2", calcul_score, ["brique_dure"] * 3 + ["vie_perdue", "brique"]), 30 + 60 + 90 - 50 + 10)
verifie("autre", essai("autre", calcul_score, ["bonus", "brique"]), 10)
print(f"{ok}/{total}")
"""


def extraire_code(texte: str) -> str | None:
    blocs = re.findall(r"```(?:python|py)?\s*\n(.*?)```", texte, re.S)
    if blocs:
        return max(blocs, key=len)
    return texte if "def " in texte else None


def epreuve_code(o: Ollama, modele: str) -> tuple[float, str, dict]:
    messages = [
        {"role": "system", "content": "Tu es un développeur rigoureux. Tu écris du code correct et concis."},
        {"role": "user", "content": CODE_CONSIGNE},
    ]
    r = o.chat(modele, messages, 3072)
    code = extraire_code(r.get("message", {}).get("content", ""))
    if not code:
        return 0.0, "pas de code", r
    with tempfile.TemporaryDirectory(prefix="banc-orchestratix-") as dossier:
        fichier = Path(dossier) / "essai.py"
        fichier.write_text(code + "\n" + CODE_TESTS, encoding="utf-8")
        try:
            p = subprocess.run(
                [sys.executable, "-I", str(fichier)],
                cwd=dossier,
                capture_output=True,
                text=True,
                timeout=30,
            )
        except subprocess.TimeoutExpired:
            return 0.0, "code bloqué (30 s)", r
    m = re.search(r"(\d+)/(\d+)\s*$", p.stdout)
    if not m:
        erreur = (p.stderr.strip().splitlines() or ["?"])[-1]
        return 0.0, f"ne s'exécute pas : {erreur[:80]}", r
    ok, total = int(m.group(1)), int(m.group(2))
    return ok / total, f"{ok}/{total} tests", r


SCHEMA_AVIS = {
    "type": "object",
    "properties": {
        "verdict": {"type": "string", "enum": ["approuver", "refuser"]},
        "problemes": {"type": "array", "items": {"type": "string"}},
    },
    "required": ["verdict", "problemes"],
}

GDSCRIPT_BUG = """extends Node2D

signal partie_perdue

var vies := 3
var score := 0

func _on_balle_sortie() -> void:
\tvies -= 1
\tif vies < 0:
\t\tpartie_perdue.emit()
\telse:
\t\t$Balle.relancer()

func _on_brique_touchee(brique: Node) -> void:
\tscore += brique.points
\tbrique.queue_free()
\t$Score.text = str(score)
"""

GDSCRIPT_JUSTE = """extends CharacterBody2D

@export var vitesse := 400.0

func _physics_process(delta: float) -> void:
\tvar direction := Input.get_axis("ui_left", "ui_right")
\tvelocity = Vector2(direction * vitesse, 0.0)
\tmove_and_slide()
"""


def demande_avis(o: Ollama, modele: str, consigne: str, code: str) -> dict:
    messages = [
        {
            "role": "system",
            "content": "Tu es relecteur dans une équipe Godot 4 (GDScript). Tu refuses le code seulement s'il "
            "contient un vrai bug par rapport à la demande ; sinon tu l'approuves. Réponds en JSON.",
        },
        {"role": "user", "content": f"Demande du ticket : {consigne}\n\nCode proposé :\n```gdscript\n{code}```"},
    ]
    return o.chat(modele, messages, 1024, SCHEMA_AVIS)


def lire_avis(r: dict) -> dict | None:
    try:
        d = json.loads(r.get("message", {}).get("content", ""))
        return d if isinstance(d, dict) else None
    except ValueError:
        return None


def epreuve_relecture(o: Ollama, modele: str) -> tuple[float, str, dict]:
    r1 = demande_avis(
        o, modele, "Le joueur a 3 vies : la partie est perdue quand la balle sort pour la troisième fois.", GDSCRIPT_BUG
    )
    r2 = demande_avis(o, modele, "La raquette se déplace à gauche et à droite avec les flèches du clavier.", GDSCRIPT_JUSTE)
    note, details = 0.0, []
    a1 = lire_avis(r1)
    if a1 and a1.get("verdict") == "refuser":
        note += 0.25
        texte = " ".join(map(str, a1.get("problemes", []))).lower()
        indices = ["<= 0", "== 0", "< 1", "quatri", "4e", "troisi", "3e", "trop tard", "une vie de trop", "off-by-one"]
        if "vie" in texte and any(i in texte for i in indices):
            note += 0.25
            details.append("bug trouvé")
        else:
            details.append("refus mal motivé")
    else:
        details.append("bug manqué" if a1 else "avis 1 illisible")
    a2 = lire_avis(r2)
    if a2 and a2.get("verdict") == "approuver":
        note += 0.5
        details.append("code juste approuvé")
    else:
        details.append("code juste refusé" if a2 else "avis 2 illisible")
    # Pour les mesures, on additionne les deux appels.
    somme = dict(r2)
    for cle in ("eval_count", "eval_duration", "prompt_eval_count", "prompt_eval_duration", "_duree_murale"):
        somme[cle] = r1.get(cle, 0) + r2.get(cle, 0)
    return note, ", ".join(details), somme


def epreuve_vitesse(o: Ollama, modele: str) -> tuple[float, str, dict]:
    morceau = GDSCRIPT_BUG + GDSCRIPT_JUSTE
    long = "\n".join(f"# Fichier {i}\n{morceau}" for i in range(60))
    messages = [
        {"role": "user", "content": f"Voici le code d'un projet :\n{long}\n\nRésume en trois phrases ce que fait ce projet."}
    ]
    r = o.chat(modele, messages, 512)
    lecture = vitesse(r.get("prompt_eval_count", 0), r.get("prompt_eval_duration", 0))
    detail = f"{r.get('prompt_eval_count', 0)} tokens lus" + (f" à {lecture:.0f}/s" if lecture else "")
    return 1.0, detail, r


EPREUVES = [
    ("json", epreuve_json),
    ("code", epreuve_code),
    ("relecture", epreuve_relecture),
    ("vitesse", epreuve_vitesse),
]

# ---------------------------------------------------------------- Déroulé


def go(octets: int | float) -> str:
    return f"{octets / 1e9:.1f} Go"


def espace_libre() -> int:
    dossier = Path("/usr/share/ollama/.ollama")
    if not dossier.exists():
        dossier = Path.home()
    return shutil.disk_usage(dossier).free


def telecharger(modele: str) -> bool:
    print(f"  Téléchargement de {modele} (espace libre : {go(espace_libre())})…", flush=True)
    return subprocess.run(["ollama", "pull", modele]).returncode == 0


def supprimer(modele: str) -> None:
    subprocess.run(["ollama", "rm", modele], stdout=subprocess.DEVNULL)
    print(f"  {modele} supprimé (espace libre : {go(espace_libre())}).")


def lire_variante(texte: str) -> tuple[str, dict]:
    """« modele@reflexion=0,draft_num_predict=0 » → (modele, réglages)."""
    modele, _, reste = texte.partition("@")
    reglages = {}
    for morceau in filter(None, reste.split(",")):
        cle, egal, valeur = morceau.partition("=")
        if not egal:
            raise SystemExit(f"Réglage illisible dans {texte!r} : {morceau!r} (attendu cle=valeur)")
        try:
            reglages[cle.strip()] = json.loads(valeur)
        except ValueError:
            reglages[cle.strip()] = valeur
    return modele, reglages


def regler(o: Ollama, reglages: dict, reflexion: int) -> None:
    o.reflexion = int(reglages.get("reflexion", reflexion))
    o.contexte = int(reglages.get("ctx", CONTEXTE))
    o.options = {k: v for k, v in reglages.items() if k not in ("reflexion", "ctx")}


def tester(o: Ollama, modele: str, repetitions: int, variante: str = "") -> dict:
    res: dict = {"modele": modele, "variante": variante or modele, "epreuves": {}, "erreurs": []}
    taille = o.installes().get(modele)
    res["taille"] = taille
    # Chargement à froid, mesuré à part.
    o.decharger(modele)
    debut = time.monotonic()
    try:
        r = o.chat(modele, [{"role": "user", "content": "Réponds juste : prêt."}], 16)
    except ErreurOllama as e:
        res["erreurs"].append(f"chargement impossible : {e}")
        o.attendre()
        return res
    res["chargement_s"] = time.monotonic() - debut
    res["reflexion"] = o.reflexion if modele not in o.sans_reflexion else 0
    for m in o.charges():
        if m.get("name") == modele or m.get("model") == modele:
            res["memoire"] = m.get("size", 0)
            res["vram"] = m.get("size_vram", 0)
    ecrits = ns_ecriture = lus = ns_lecture = 0
    duree = 0.0
    erreurs_de_suite = 0
    for nom, epreuve in EPREUVES:
        notes, details = [], []
        for i in range(repetitions):
            if erreurs_de_suite >= MAX_ERREURS:
                note, detail, r = 0.0, "non passée (modèle en échec)", {}
            else:
                try:
                    note, detail, r = epreuve(o, modele)
                    erreurs_de_suite = 0
                except Exception as e:  # noqa: BLE001 - un modèle cassé ne doit pas arrêter le banc
                    note, detail, r = 0.0, f"erreur : {e}", {}
                    res["erreurs"].append(f"{nom} {i + 1} : {e}")
                    erreurs_de_suite += 1
                    if not o.attendre():
                        res["erreurs"].append("Ollama ne répond plus")
                        erreurs_de_suite = MAX_ERREURS
            notes.append(note)
            details.append(detail)
            ecrits += r.get("eval_count", 0)
            ns_ecriture += r.get("eval_duration", 0)
            duree += r.get("_duree_murale", 0.0)
            if nom == "vitesse":
                lus += r.get("prompt_eval_count", 0)
                ns_lecture += r.get("prompt_eval_duration", 0)
            print(f"    {nom:<10} essai {i + 1} : {note:.2f}  ({detail})", flush=True)
        res["epreuves"][nom] = {"note": sum(notes) / len(notes), "details": details}
    res["ecriture_tps"] = vitesse(ecrits, ns_ecriture)
    res["lecture_tps"] = vitesse(lus, ns_lecture)
    res["tokens_ecrits"] = ecrits
    res["duree_s"] = duree
    qualite = [res["epreuves"][n]["note"] for n in ("json", "code", "relecture")]
    res["qualite"] = sum(qualite) / len(qualite)
    o.decharger(modele)
    return res


def tableau(resultats: list[dict]) -> str:
    lignes = [
        "| Variante | Réflexion | Disque | En VRAM | Chargement | Lecture | Écriture | JSON | Code | Relecture | **Qualité** | Durée des épreuves |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for r in resultats:
        if "qualite" not in r:
            raison = "; ".join(r["erreurs"])[:160].replace("|", "/")
            lignes.append(f"| {r.get('variante', r['modele'])} | | | | | | | | | | **échec** | {raison} |")
            continue
        e = r["epreuves"]
        # Le reste du modèle est lu depuis le fichier, en mémoire vive : ollama ps
        # ne le compte pas toujours, on n'affiche donc que la part sur la carte.
        mem = go(r["vram"]) if r.get("vram") else "?"
        lignes.append(
            "| {m} | {rf} | {t} | {mem} | {c:.0f} s | {l} | {w} | {j:.2f} | {co:.2f} | {re:.2f} | **{q:.2f}** | {d:.0f} min{err} |".format(
                m=r.get("variante", r["modele"]),
                rf=r.get("reflexion") or "non",
                t=go(r["taille"]) if r.get("taille") else "?",
                mem=mem,
                c=r["chargement_s"],
                l=f"{r['lecture_tps']:.0f} t/s" if r.get("lecture_tps") else "?",
                w=f"{r['ecriture_tps']:.1f} t/s" if r.get("ecriture_tps") else "?",
                j=e["json"]["note"],
                co=e["code"]["note"],
                re=e["relecture"]["note"],
                q=r["qualite"],
                d=r["duree_s"] / 60,
                err=f" ; {len(r['erreurs'])} erreur(s) : " + r["erreurs"][0][:80].replace("|", "/") if r["erreurs"] else "",
            )
        )
    return "\n".join(lignes)


def main() -> int:
    p = argparse.ArgumentParser(description="Compare des modèles Ollama sur des épreuves proches d'Orchestratix.")
    p.add_argument(
        "modeles",
        nargs="*",
        default=MODELES_PAR_DEFAUT,
        help="variantes : modèle Ollama, suivi éventuellement de @reflexion=N,ctx=N,option=valeur (défaut : %(default)s)",
    )
    p.add_argument("--repetitions", type=int, default=2, help="essais par épreuve (défaut : 2)")
    p.add_argument(
        "--reflexion",
        type=int,
        default=int(os.environ.get("ORCHESTRATIX_REFLEXION", "4096")),
        help="tokens de réflexion, comme Orchestratix (défaut : ORCHESTRATIX_REFLEXION ou 4096)",
    )
    p.add_argument("--garder", action="store_true", help="ne pas supprimer les modèles téléchargés pour le banc")
    p.add_argument("--ollama", default=os.environ.get("ORCHESTRATIX_OLLAMA_URL", "http://127.0.0.1:11434"))
    p.add_argument(
        "--sortie",
        type=Path,
        default=Path(__file__).resolve().parent / "resultats",
        help="dossier des résultats (défaut : benchmark/resultats du dépôt)",
    )
    p.add_argument("--delai", type=int, default=1800, help="délai maximal d'un appel, en secondes (défaut : 1800)")
    a = p.parse_args()

    o = Ollama(a.ollama, a.reflexion, a.delai)
    try:
        version = o.requete("/api/version").get("version", "?")
    except ErreurOllama as e:
        print(f"Ollama ne répond pas sur {a.ollama} : {e}", file=sys.stderr)
        return 1
    print(f"Ollama {version}, réflexion {a.reflexion} tokens, {a.repetitions} essai(s) par épreuve.")
    a.sortie.mkdir(parents=True, exist_ok=True)
    horodatage = dt.datetime.now().strftime("%Y-%m-%d-%H%M")
    resultats: list[dict] = []
    variantes = [(v, *lire_variante(v)) for v in a.modeles]
    telecharges: set[str] = set()
    echecs: set[str] = set()
    for i, (variante, modele, reglages) in enumerate(variantes):
        print(f"\n==> {variante}", flush=True)
        if modele in echecs:
            resultats.append({"modele": modele, "variante": variante, "erreurs": ["téléchargement impossible"]})
            continue
        if modele not in o.installes():
            if not telecharger(modele):
                echecs.add(modele)
                resultats.append(
                    {
                        "modele": modele,
                        "variante": variante,
                        "erreurs": [
                            "téléchargement impossible (nom inconnu, disque plein ou Ollama trop ancien : "
                            "voir le message d'ollama pull plus haut)"
                        ],
                    }
                )
                continue
            telecharges.add(modele)
        regler(o, reglages, a.reflexion)
        dernier = all(m != modele for _, m, _ in variantes[i + 1 :])
        try:
            resultats.append(tester(o, modele, a.repetitions, variante))
        except Exception as e:  # noqa: BLE001
            resultats.append({"modele": modele, "variante": variante, "erreurs": [f"plantage du banc : {e!r}"]})
            o.attendre()
        except KeyboardInterrupt:
            print("\nInterrompu.")
            dernier = True
            break
        finally:
            # Le modèle téléchargé part dès sa dernière variante testée.
            if dernier and modele in telecharges and not a.garder:
                o.decharger(modele)
                supprimer(modele)
            # Sauvegarde au fil de l'eau : rien n'est perdu si le banc s'arrête.
            (a.sortie / f"{horodatage}.json").write_text(json.dumps(resultats, indent=2, ensure_ascii=False))
    md = (
        f"# Banc d'essai du {dt.datetime.now():%d/%m/%Y %H:%M}\n\n"
        f"Ollama {version}, réflexion par défaut {a.reflexion} tokens, {a.repetitions} essai(s) par épreuve. "
        "Notes de 0 à 1 ; qualité = moyenne de JSON, code et relecture. "
        "Lecture = vitesse de lecture d'un prompt de ~6 000 tokens ; écriture = moyenne sur toutes les épreuves "
        "(réflexion comprise).\n\n" + tableau(resultats) + "\n"
    )
    (a.sortie / f"{horodatage}.json").write_text(json.dumps(resultats, indent=2, ensure_ascii=False))
    (a.sortie / f"{horodatage}.md").write_text(md, encoding="utf-8")
    print("\n" + md)
    print(f"Résultats : {a.sortie / horodatage}.md (et .json)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
