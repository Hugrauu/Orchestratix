#!/usr/bin/env bash
# Met Orchestratix à jour sans sudo : récupère main, recompile les
# programmes déjà installés et redémarre le service orchestratixd.
# Lancé par le bouton « Mettre à jour » de la page web (ou à la main).
#
# Ne fait pas ce qui demande sudo (paquets, Docker, Ollama, Forgejo) :
# pour ça, relancez ./installer.sh sur le PC.

if [ -z "${BASH_VERSION:-}" ]; then
    exec bash "$0" "$@"
fi
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
BIN_DIR=$HOME/.local/bin
UNIT_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user

etape() { printf '\n==> %s\n' "$*"; }
echec() { printf 'Erreur : %s\n' "$*" >&2; exit 1; }

# Lancé par systemd, le PATH ne contient pas cargo.
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
command -v cargo >/dev/null || echec "cargo introuvable : relancez ./installer.sh sur le PC."

cd "$ROOT"
etape "Code source ($ROOT)"
branche=$(git rev-parse --abbrev-ref HEAD)
[ "$branche" = main ] || echec "le dépôt est sur la branche « $branche » : revenez sur main (git checkout main) sur le PC."
modifies=$(git status --porcelain --untracked-files=no)
[ -z "$modifies" ] \
    || echec "des fichiers suivis ont été modifiés à la main, rien n'est fait :
$modifies"
avant=$(git rev-parse --short HEAD)
git pull --ff-only --quiet origin main
apres=$(git rev-parse --short HEAD)
if [ "$avant" = "$apres" ]; then
    echo "Déjà à jour ($apres)."
else
    echo "$avant → $apres :"
    git log --format='  - %s' "$avant..$apres"
fi

etape "Compilation"
installer() {
    cargo install --quiet --locked --path "crates/$1" --root "$HOME/.local"
    echo "Installé : $2"
}
installer orchestratix-cli orchestratix
installer orchestratix-daemon orchestratixd
# La fenêtre seulement si elle avait été installée.
if [ -x "$BIN_DIR/orchestratix-bureau" ]; then
    installer orchestratix-bureau orchestratix-bureau
fi
# Fichier des réglages (modèles, adresses…) : créé s'il manque, avec les
# réglages de l'ancien fichier env.
"$BIN_DIR/orchestratix" config creer

etape "Redémarrage du service"
if [ -d "$UNIT_DIR" ]; then
    sed "s#@BIN_DIR@#$BIN_DIR#g" deploy/acces-distant/orchestratixd.service \
        >"$UNIT_DIR/orchestratixd.service"
    systemctl --user daemon-reload
fi
echo "Mise à jour terminée ($apres). Le service redémarre : rechargez la page dans quelques secondes."
# En dernier : ce script peut être un enfant du service.
systemctl --user restart orchestratixd.service
