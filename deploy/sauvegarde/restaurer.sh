#!/usr/bin/env bash
# Remet en place une sauvegarde faite par sauvegarder.sh. Appelé par
# « ./installer.sh --restaurer ARCHIVE », qui installe ensuite tout le reste
# (paquets, Ollama et le modèle, service, VPN) en reprenant les données
# restaurées : mêmes comptes, mêmes jetons, mêmes dépôts, mêmes téléphones.
#
#   deploy/sauvegarde/restaurer.sh ARCHIVE [--ecraser]
#
# Par prudence, rien n'est remplacé si Orchestratix a déjà des données sur
# cette machine, sauf avec --ecraser : les réglages et la base actuels sont
# alors mis de côté (renommés en *.avant-restauration-DATE) et le Forgejo
# actuel est remplacé.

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

etape() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }
info() { printf '    %s\n' "$*"; }
echec() { printf '\033[1;31mErreur : %s\033[0m\n' "$*" >&2; exit 1; }

ARCHIVE=""
ECRASER=0
while [ $# -gt 0 ]; do
    case "$1" in
        --ecraser) ECRASER=1 ;;
        --aide|-h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        -*) echo "Option inconnue : $1" >&2; exit 2 ;;
        *) ARCHIVE=$1 ;;
    esac
    shift
done
[ -n "$ARCHIVE" ] || echec "indiquez l'archive à restaurer (voir --aide)."
[ -f "$ARCHIVE" ] || echec "archive introuvable : $ARCHIVE"
[ "$(id -u)" -ne 0 ] || echec "lancez ce script avec votre compte (il demandera sudo si besoin)."

DOCKER=(docker)
docker info >/dev/null 2>&1 || DOCKER=(sudo docker)

etape "Restauration de $(basename "$ARCHIVE")"
TRAVAIL=$(mktemp -d)
trap 'rm -rf "$TRAVAIL"' EXIT
tar -C "$TRAVAIL" -xzf "$ARCHIVE"
SOURCE=$TRAVAIL/orchestratix
[ -f "$SOURCE/LISEZMOI" ] || echec "ce fichier n'est pas une sauvegarde d'Orchestratix."
sed -n '1,2p' "$SOURCE/LISEZMOI" | sed 's/^/    /'

# Base visée : celle des réglages restaurés, sinon l'emplacement habituel.
BASE=$DATA_DIR/orchestratix.db
if [ -f "$SOURCE/config/env" ]; then
    base_env=$(sed -n 's/^export ORCHESTRATIX_DB=//p' "$SOURCE/config/env" | tail -n 1)
    [ -z "$base_env" ] || BASE=$base_env
fi

# ---------------------------------------------------------------- Données présentes
presentes=()
[ ! -e "$CONFIG_DIR/env" ] || presentes+=("$CONFIG_DIR")
[ ! -e "$BASE" ] || presentes+=("$BASE")
! "${DOCKER[@]}" volume inspect "$VOLUME" >/dev/null 2>&1 || presentes+=("Forgejo (volume $VOLUME)")
if [ ${#presentes[@]} -gt 0 ]; then
    [ "$ECRASER" = 1 ] || echec "Orchestratix a déjà des données ici : ${presentes[*]}.
Relancez avec --ecraser pour les remplacer (réglages et base mis de côté, Forgejo remplacé)."
    suffixe=avant-restauration-$(date +%Y%m%d-%H%M%S)
    if [ -e "$CONFIG_DIR" ]; then
        mv "$CONFIG_DIR" "$CONFIG_DIR.$suffixe"
        info "Anciens réglages : $CONFIG_DIR.$suffixe"
    fi
    if [ -e "$BASE" ]; then
        for f in "$BASE" "$BASE-wal" "$BASE-shm"; do
            if [ -e "$f" ]; then mv "$f" "$f.$suffixe"; fi
        done
        info "Ancienne base : $BASE.$suffixe"
    fi
    if "${DOCKER[@]}" volume inspect "$VOLUME" >/dev/null 2>&1; then
        "${DOCKER[@]}" compose -f "$COMPOSE_FILE" down >/dev/null 2>&1 || true
        "${DOCKER[@]}" volume rm "$VOLUME" >/dev/null
        info "Ancien Forgejo supprimé."
    fi
fi

# ---------------------------------------------------------------- Réglages
if [ -d "$SOURCE/config" ]; then
    mkdir -p "$(dirname "$CONFIG_DIR")"
    cp -a "$SOURCE/config" "$CONFIG_DIR"
    chmod 700 "$CONFIG_DIR"
    info "Réglages : $CONFIG_DIR"
fi

# ---------------------------------------------------------------- Base
if [ -d "$SOURCE/donnees" ]; then
    mkdir -p "$(dirname "$BASE")"
    for fichier in "$SOURCE/donnees"/*; do
        case "$(basename "$fichier")" in
            orchestratix.db) cp -a "$fichier" "$BASE" ;;
            *) cp -a "$fichier" "$(dirname "$BASE")/" ;;
        esac
    done
    info "Base : $BASE"
fi

# ---------------------------------------------------------------- Forgejo
if [ -f "$SOURCE/forgejo.tar.gz" ]; then
    image=$(cat "$SOURCE/forgejo-image" 2>/dev/null || echo codeberg.org/forgejo/forgejo:15)
    # Étiquettes de Compose : le volume est repris comme s'il l'avait créé.
    "${DOCKER[@]}" volume create \
        --label com.docker.compose.project=orchestratix \
        --label com.docker.compose.volume=forgejo-data "$VOLUME" >/dev/null
    gzip -dc "$SOURCE/forgejo.tar.gz" \
        | "${DOCKER[@]}" run --rm -i --entrypoint tar -v "$VOLUME:/data" "$image" -C /data -xpf -
    info "Forgejo : volume $VOLUME ($image)"
fi
if [ -d "$SOURCE/runner" ]; then
    sudo rm -rf "$RUNNER_DIR"
    sudo cp -a "$SOURCE/runner" "$RUNNER_DIR"
    info "Exécuteur de CI : $RUNNER_DIR"
fi

# ---------------------------------------------------------------- Système
if [ -f "$SOURCE/systeme/wireguard.conf" ]; then
    sudo install -D -m 600 "$SOURCE/systeme/wireguard.conf" "$WG_CONF"
    info "VPN : $WG_CONF (les téléphones déjà configurés restent valables)"
fi
if [ -f "$SOURCE/systeme/ollama.conf" ]; then
    sudo install -D -m 644 "$SOURCE/systeme/ollama.conf" "$OLLAMA_REGLAGE"
    sudo systemctl daemon-reload
    if systemctl is-active --quiet ollama 2>/dev/null; then sudo systemctl restart ollama; fi
    info "Réglages d'Ollama : $OLLAMA_REGLAGE"
fi
info "Restauration terminée."
