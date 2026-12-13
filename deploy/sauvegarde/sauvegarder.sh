#!/usr/bin/env bash
# Sauvegarde tout ce qui fait l'installation d'Orchestratix sur cette
# machine, pour la reconstruire ailleurs avec :
#
#   ./installer.sh --restaurer ARCHIVE
#
#   deploy/sauvegarde/sauvegarder.sh [--dossier DOSSIER]
#
# L'archive (un seul fichier .tar.gz, lisible par vous seul) contient :
#   - la base d'Orchestratix (SQLite : tickets, journal, exigences…) ;
#   - Forgejo en entier (dépôts, tickets, pull requests, comptes, jetons) ;
#   - la configuration de l'exécuteur de CI ;
#   - ~/.config/orchestratix (réglages, jetons, mots de passe, appareils VPN) ;
#   - le VPN WireGuard du PC (/etc/wireguard/orchestratix.conf) : les
#     téléphones déjà configurés marchent sans rien rescanner ;
#   - les réglages d'Ollama posés par installer.sh.
#
# Les modèles d'Ollama (plus de 20 Go) n'y sont pas : installer.sh les
# retélécharge. Forgejo est arrêté quelques secondes pendant la copie, pour
# une copie cohérente ; l'équipe d'agents réessaie d'elle-même.
#
# L'archive contient des secrets (jetons, clés du VPN) : gardez-la sur un
# support à vous (clé USB, disque externe), pas dans un dossier partagé.

if [ -z "${BASH_VERSION:-}" ]; then
    exec bash "$0" "$@"
fi
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
CONFIG_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/orchestratix
DATA_DIR=${XDG_DATA_HOME:-$HOME/.local/share}/orchestratix
RUNNER_DIR=$ROOT/deploy/forgejo/runner
COMPOSE_FILE=$ROOT/deploy/forgejo/compose.yml
VOLUME=orchestratix_forgejo-data
WG_CONF=/etc/wireguard/orchestratix.conf
OLLAMA_REGLAGE=/etc/systemd/system/ollama.service.d/orchestratix.conf
DOSSIER=$HOME

etape() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }
info() { printf '    %s\n' "$*"; }
attention() { printf '\033[1;33m    Attention : %s\033[0m\n' "$*"; }
echec() { printf '\033[1;31mErreur : %s\033[0m\n' "$*" >&2; exit 1; }

while [ $# -gt 0 ]; do
    case "$1" in
        --dossier) DOSSIER=${2:-}; shift ;;
        --aide|-h|--help) sed -n '2,24p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "Option inconnue : $1" >&2; exit 2 ;;
    esac
    shift
done
[ "$(id -u)" -ne 0 ] || echec "lancez ce script avec votre compte (il demandera sudo si besoin)."
[ -d "$DOSSIER" ] || echec "dossier introuvable : $DOSSIER"
DOSSIER=$(cd "$DOSSIER" && pwd)

TRAVAIL=$(mktemp -d)
FORGEJO_ARRETE=0
DOCKER=(docker)
nettoyer() {
    if [ "$FORGEJO_ARRETE" = 1 ]; then
        "${DOCKER[@]}" compose -f "$COMPOSE_FILE" start forgejo runner >/dev/null 2>&1 || true
    fi
    rm -rf "$TRAVAIL"
}
trap nettoyer EXIT
umask 077
mkdir -p "$TRAVAIL/orchestratix"
CIBLE=$TRAVAIL/orchestratix

# ---------------------------------------------------------------- Réglages
etape "Réglages ($CONFIG_DIR)"
if [ -d "$CONFIG_DIR" ]; then
    cp -a "$CONFIG_DIR" "$CIBLE/config"
    info "Copiés."
    # shellcheck disable=SC1091
    if [ -f "$CONFIG_DIR/env" ]; then . "$CONFIG_DIR/env"; fi
else
    attention "aucun réglage : Orchestratix n'a pas l'air installé ici."
fi

# ---------------------------------------------------------------- Base
etape "Base d'Orchestratix"
BASE=${ORCHESTRATIX_DB:-$DATA_DIR/orchestratix.db}
if [ -f "$BASE" ]; then
    mkdir -p "$CIBLE/donnees"
    # Copie cohérente même si l'équipe écrit dedans au même moment.
    python3 - "$BASE" "$CIBLE/donnees/orchestratix.db" <<'EOF'
import sqlite3, sys
source = sqlite3.connect(sys.argv[1], timeout=60)
copie = sqlite3.connect(sys.argv[2])
with copie:
    source.backup(copie)
copie.close()
source.close()
EOF
    # Les autres fichiers du dossier (journal de mise à jour…).
    for fichier in "$(dirname "$BASE")"/*; do
        case "$fichier" in
            "$BASE" | "$BASE"-wal | "$BASE"-shm | "$BASE"-journal) ;;
            *) if [ -e "$fichier" ]; then cp -a "$fichier" "$CIBLE/donnees/"; fi ;;
        esac
    done
    info "$BASE ($(du -h "$CIBLE/donnees/orchestratix.db" | cut -f1))"
else
    info "Pas de base ($BASE) : rien à copier."
fi

# ---------------------------------------------------------------- Forgejo
etape "Forgejo"
docker info >/dev/null 2>&1 || DOCKER=(sudo docker)
if command -v docker >/dev/null && "${DOCKER[@]}" volume inspect "$VOLUME" >/dev/null 2>&1; then
    image=$("${DOCKER[@]}" inspect -f '{{.Config.Image}}' orchestratix-forgejo 2>/dev/null \
        || echo codeberg.org/forgejo/forgejo:15)
    if [ "$("${DOCKER[@]}" inspect -f '{{.State.Running}}' orchestratix-forgejo 2>/dev/null)" = true ]; then
        FORGEJO_ARRETE=1
        "${DOCKER[@]}" compose -f "$COMPOSE_FILE" stop runner forgejo >/dev/null
        info "Forgejo arrêté le temps de la copie."
    fi
    "${DOCKER[@]}" run --rm --entrypoint tar -v "$VOLUME:/data:ro" "$image" -C /data -cf - . \
        | gzip -1 >"$CIBLE/forgejo.tar.gz"
    printf '%s\n' "$image" >"$CIBLE/forgejo-image"
    if [ "$FORGEJO_ARRETE" = 1 ]; then
        "${DOCKER[@]}" compose -f "$COMPOSE_FILE" start forgejo runner >/dev/null
        FORGEJO_ARRETE=0
        info "Forgejo redémarré."
    fi
    info "Volume $VOLUME ($(du -h "$CIBLE/forgejo.tar.gz" | cut -f1))"
else
    info "Pas de Forgejo sur cette machine."
fi
if [ -f "$RUNNER_DIR/config.yml" ]; then
    # Les fichiers de l'exécuteur appartiennent à root (conteneur).
    sudo cp -a "$RUNNER_DIR" "$CIBLE/runner"
    sudo chown -R "$(id -u):$(id -g)" "$CIBLE/runner"
    info "Configuration de l'exécuteur de CI."
fi

# ---------------------------------------------------------------- Système
etape "VPN et réglages d'Ollama"
mkdir -p "$CIBLE/systeme"
if sudo test -f "$WG_CONF"; then
    # Lu avec sudo, écrit avec votre compte : c'est voulu.
    # shellcheck disable=SC2024
    sudo cat "$WG_CONF" >"$CIBLE/systeme/wireguard.conf"
    info "$WG_CONF"
else
    info "Pas de VPN."
fi
if [ -f "$OLLAMA_REGLAGE" ]; then
    cp "$OLLAMA_REGLAGE" "$CIBLE/systeme/ollama.conf"
    info "$OLLAMA_REGLAGE"
fi

# ---------------------------------------------------------------- Archive
etape "Archive"
cat >"$CIBLE/LISEZMOI" <<EOF
Sauvegarde d'Orchestratix faite le $(date '+%d/%m/%Y à %H:%M') sur $(uname -n)
Version : $(git -C "$ROOT" rev-parse --short HEAD 2>/dev/null || echo inconnue)
Restauration sur une autre machine :
  git clone https://github.com/Hugrauu/Orchestratix && cd Orchestratix
  ./installer.sh --restaurer CE_FICHIER
EOF
ARCHIVE=$DOSSIER/orchestratix-sauvegarde-$(date +%Y%m%d-%H%M).tar.gz
tar -C "$TRAVAIL" -czf "$ARCHIVE" orchestratix
chmod 600 "$ARCHIVE"
info "$ARCHIVE ($(du -h "$ARCHIVE" | cut -f1))"
info "Elle contient des secrets : gardez-la sur un support à vous."
info "Restauration : ./installer.sh --restaurer $ARCHIVE"
