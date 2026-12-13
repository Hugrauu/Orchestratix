#!/usr/bin/env bash
# shellcheck disable=SC1090,SC1091
# Installe et déploie Orchestratix sur Ubuntu, de zéro ou par-dessus une
# installation existante (le script peut être relancé sans risque).
#
#   ./installer.sh                  tout installer
#   ./installer.sh --aide           options
#
# Étapes : paquets système et Docker, Rust, compilation d'Orchestratix,
# l'interface graphique et son entrée dans le menu d'Ubuntu, Ollama et le
# modèle, Forgejo et son exécuteur de CI (Docker), comptes,
# jetons, dépôt de jeu prêt pour les agents, variables d'environnement.

# Lancé avec « sh installer.sh » (dash sous Ubuntu) : on se relance sous bash.
if [ -z "${BASH_VERSION:-}" ]; then
    exec bash "$0" "$@"
fi
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
CONFIG_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/orchestratix
ENV_FILE=$CONFIG_DIR/env
PASSWORD_FILE=$CONFIG_DIR/forgejo-mots-de-passe
FORGEJO_URL=http://127.0.0.1:3000
COMPOSE_FILE=$ROOT/deploy/forgejo/compose.yml
RUNNER_DIR=$ROOT/deploy/forgejo/runner
BIN_DIR=$HOME/.local/bin
ORCH=$BIN_DIR/orchestratix

UTILISATEUR=${USER:-$(id -un)}
# Un compte Forgejo par agent : « compte:SUFFIXE » où SUFFIXE complète
# ORCHESTRATIX_FORGEJO_TOKEN_SUFFIXE.
AGENTS=(developpeur:DEVELOPPEUR relecteur:RELECTEUR testeur:TESTEUR integrateur:INTEGRATEUR
    chef-de-projet:CHEF responsable-dev:RESPONSABLE_DEV menage:MENAGE)
DEPOT=jeu
# Qwen3.6 35B-A3B (mélange d'experts, ~24 Go) : Ollama met les couches
# communes sur la carte et les experts en mémoire vive.
MODELE=qwen3.6:35b-a3b
# Ollama place les experts en mémoire vive depuis la 0.30.
OLLAMA_MINI=0.30.0
AVEC_OLLAMA=1
AVEC_MODELE=1
AVEC_FORGEJO=1
AVEC_INTERFACE=1
AVEC_GODOT=1
# Godot local, pour le banc d'essai des modèles (benchmark/) et pour lancer
# le jeu : même version que la CI des agents (tests-godot.yml).
GODOT_VERSION=4.7.2
GODOT_DIR=${XDG_DATA_HOME:-$HOME/.local/share}/godot

aide() {
    cat <<EOF
Usage : ./installer.sh [options]

  --utilisateur NOM   compte Forgejo administrateur (défaut : $UTILISATEUR)
  --depot NOM         dépôt de jeu à créer pour les agents (défaut : $DEPOT)
  --modele NOM        modèle Ollama à télécharger (défaut : $MODELE)
  --sans-ollama       ne pas installer ni configurer Ollama
  --sans-modele       ne pas télécharger le modèle
  --sans-forgejo      ne pas déployer Forgejo ni l'exécuteur de CI
  --sans-interface    ne pas installer la fenêtre orchestratix-bureau
  --sans-godot        ne pas installer Godot $GODOT_VERSION dans ~/.local/bin/godot
  --aide              afficher cette aide
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --utilisateur) UTILISATEUR=$2; shift ;;
        --depot) DEPOT=$2; shift ;;
        --modele) MODELE=$2; shift ;;
        --sans-ollama) AVEC_OLLAMA=0 ;;
        --sans-modele) AVEC_MODELE=0 ;;
        --sans-forgejo) AVEC_FORGEJO=0 ;;
        --sans-interface) AVEC_INTERFACE=0 ;;
        --sans-godot) AVEC_GODOT=0 ;;
        --aide|-h|--help) aide; exit 0 ;;
        *) echo "Option inconnue : $1" >&2; aide >&2; exit 2 ;;
    esac
    shift
done

etape() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }
info() { printf '    %s\n' "$*"; }
attention() { printf '\033[1;33m    Attention : %s\033[0m\n' "$*"; }
echec() { printf '\033[1;31mErreur : %s\033[0m\n' "$*" >&2; exit 1; }

# Attend qu'une adresse réponde (jusqu'à $2 secondes).
attendre() {
    local url=$1 delai=${2:-120} i
    for ((i = 0; i < delai; i += 2)); do
        curl -fsS -o /dev/null "$url" 2>/dev/null && return 0
        sleep 2
    done
    return 1
}

# Réponse du dernier appel à l'API de Forgejo.
REPONSE=$(mktemp)
trap 'rm -f "$REPONSE"' EXIT

# Lit un champ d'un JSON reçu sur l'entrée standard.
champ() { python3 -c 'import json,sys; print(json.load(sys.stdin).get(sys.argv[1], ""))' "$1"; }

[ "$(id -u)" -ne 0 ] || echec "lancez ce script sans sudo : il demandera le mot de passe quand il en a besoin."

# ---------------------------------------------------------------- Système
etape "Système"
if [ -r /etc/os-release ]; then
    . /etc/os-release
    info "${PRETTY_NAME:-inconnu}"
    [ "${ID:-}" = ubuntu ] || attention "seul Ubuntu est pris en charge ; la suite peut échouer."
    [ "${VERSION_ID:-}" = 26.04 ] || attention "Orchestratix vise Ubuntu 26.04."
fi

# ---------------------------------------------------------------- Paquets
etape "Paquets système"
paquets=(curl ca-certificates git build-essential pkg-config openssl python3 unzip)
command -v docker >/dev/null || paquets+=(docker.io)
docker compose version >/dev/null 2>&1 || paquets+=(docker-compose-v2)
# La fenêtre : OpenGL (Mesa, dont llvmpipe pour le rendu CPU) et le clavier X11.
[ "$AVEC_INTERFACE" = 0 ] || paquets+=(libgl1 libegl1 libgl1-mesa-dri libxkbcommon-x11-0)
manquants=()
for p in "${paquets[@]}"; do
    dpkg-query -W -f='${Status}' "$p" 2>/dev/null | grep "install ok installed" >/dev/null || manquants+=("$p")
done
if [ ${#manquants[@]} -gt 0 ]; then
    info "À installer : ${manquants[*]}"
    sudo apt-get update -qq
    sudo DEBIAN_FRONTEND=noninteractive apt-get install -y -qq "${manquants[@]}"
else
    info "Tout est déjà installé."
fi

# ---------------------------------------------------------------- Docker
DOCKER=(docker)
RECONNEXION=0
if [ "$AVEC_FORGEJO" = 1 ]; then
    etape "Docker"
    sudo systemctl enable --now docker >/dev/null 2>&1 || true
    if ! id -nG "$USER" | tr ' ' '\n' | grep -x docker >/dev/null; then
        sudo usermod -aG docker "$USER"
        RECONNEXION=1
        info "Vous êtes ajouté au groupe docker (effectif à la prochaine connexion)."
    fi
    # En attendant la reconnexion, on passe par sudo.
    docker info >/dev/null 2>&1 || DOCKER=(sudo docker)
    "${DOCKER[@]}" info >/dev/null || echec "Docker ne répond pas (sudo systemctl status docker)."
    info "$("${DOCKER[@]}" version --format 'Docker {{.Server.Version}}')"
fi

# ---------------------------------------------------------------- Rust
etape "Rust"
[ -f "$HOME/.cargo/env" ] && . "$HOME/.cargo/env"
if ! command -v cargo >/dev/null; then
    info "Installation de rustup…"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    . "$HOME/.cargo/env"
fi
info "$(cd "$ROOT" && cargo --version)"

# ---------------------------------------------------------------- Compilation
etape "Compilation d'Orchestratix"
(cd "$ROOT" && cargo install --quiet --locked --path crates/orchestratix-cli --root "$HOME/.local")
info "Installé : $ORCH"
# Le service de fond : page web de pilotage (accès à distance).
(cd "$ROOT" && cargo install --quiet --locked --path crates/orchestratix-daemon --root "$HOME/.local")
info "Installé : $BIN_DIR/orchestratixd"
# L'interface graphique (egui) : une fenêtre légère, à lancer quand on veut.
if [ "$AVEC_INTERFACE" = 1 ]; then
    (cd "$ROOT" && cargo install --quiet --locked --path crates/orchestratix-bureau --root "$HOME/.local")
    info "Installé : $BIN_DIR/orchestratix-bureau"
    DATA_DIR=${XDG_DATA_HOME:-$HOME/.local/share}
    install -Dm644 "$ROOT/deploy/bureau/orchestratix.svg" \
        "$DATA_DIR/icons/hicolor/scalable/apps/orchestratix.svg"
    mkdir -p "$DATA_DIR/applications"
    sed "s#@BIN_DIR@#$BIN_DIR#g" "$ROOT/deploy/bureau/orchestratix-bureau.desktop" \
        >"$DATA_DIR/applications/orchestratix-bureau.desktop"
    if command -v update-desktop-database >/dev/null; then
        update-desktop-database -q "$DATA_DIR/applications" 2>/dev/null || true
    fi
    if command -v gtk-update-icon-cache >/dev/null; then
        gtk-update-icon-cache -q -t "$DATA_DIR/icons/hicolor" 2>/dev/null || true
    fi
    info "Entrée « Orchestratix » ajoutée au menu des applications."
fi
case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *) export PATH="$BIN_DIR:$PATH" ;;
esac

# ---------------------------------------------------------------- Godot
if [ "$AVEC_GODOT" = 1 ]; then
    etape "Godot $GODOT_VERSION"
    binaire=$GODOT_DIR/Godot_v${GODOT_VERSION}-stable_linux.x86_64
    if [ -x "$binaire" ]; then
        info "Déjà présent : $binaire"
    else
        info "Téléchargement de la version officielle (GitHub)…"
        archive=$(mktemp --suffix=.zip)
        curl -fsSL -o "$archive" \
            "https://github.com/godotengine/godot/releases/download/${GODOT_VERSION}-stable/Godot_v${GODOT_VERSION}-stable_linux.x86_64.zip" \
            || echec "téléchargement de Godot impossible (relancez avec --sans-godot pour passer)."
        mkdir -p "$GODOT_DIR"
        unzip -oq "$archive" -d "$GODOT_DIR"
        rm -f "$archive"
        chmod +x "$binaire"
        info "Installé : $binaire"
    fi
    # La commande « godot » pointe vers cette version, sauf si une autre
    # installation (paquet, flatpak exporté…) l'occupe déjà.
    if [ -L "$BIN_DIR/godot" ] || [ ! -e "$BIN_DIR/godot" ]; then
        mkdir -p "$BIN_DIR"
        ln -sfn "$binaire" "$BIN_DIR/godot"
        info "Commande : $BIN_DIR/godot"
    else
        info "$BIN_DIR/godot existe déjà, laissé tel quel."
    fi
fi

# ---------------------------------------------------------------- Ollama
if [ "$AVEC_OLLAMA" = 1 ]; then
    etape "Ollama"
    version_ollama() { ollama -v 2>/dev/null | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | tail -n 1; }
    if ! command -v ollama >/dev/null; then
        info "Installation d'Ollama (script officiel)…"
        curl -fsSL https://ollama.com/install.sh | sh
    else
        actuelle=$(version_ollama)
        if [ -n "$actuelle" ] && [ "$(printf '%s\n%s\n' "$OLLAMA_MINI" "$actuelle" | sort -V | head -n 1)" != "$OLLAMA_MINI" ]; then
            info "Ollama $actuelle est trop ancien pour garder les experts en mémoire vive : mise à jour…"
            curl -fsSL https://ollama.com/install.sh | sh
        fi
    fi
    # Un seul modèle en mémoire à la fois : la carte n'a que 8 Go.
    reglage=/etc/systemd/system/ollama.service.d/orchestratix.conf
    if [ ! -f "$reglage" ] && systemctl list-unit-files ollama.service >/dev/null 2>&1; then
        sudo mkdir -p "$(dirname "$reglage")"
        printf '[Service]\nEnvironment="OLLAMA_MAX_LOADED_MODELS=1"\n' | sudo tee "$reglage" >/dev/null
        sudo systemctl daemon-reload
        sudo systemctl restart ollama
        info "Réglage : un seul modèle chargé à la fois."
    fi
    attendre http://127.0.0.1:11434/api/version 60 || echec "Ollama ne répond pas (journalctl -u ollama)."
    info "Ollama $(curl -fsS http://127.0.0.1:11434/api/version | champ version)"
    if [ "$AVEC_MODELE" = 1 ]; then
        if ollama list | awk 'NR > 1 {print $1}' | grep -x "$MODELE" >/dev/null; then
            info "Modèle $MODELE déjà présent."
        else
            # Le modèle va dans le dossier d'Ollama (service systemd) ou dans ~/.ollama.
            dossier=/usr/share/ollama/.ollama
            [ -d "$dossier" ] || dossier=$HOME
            libre=$(df -Pk "$dossier" | awk 'NR == 2 {print int($4 / 1048576)}')
            info "Espace libre pour les modèles : $libre Go."
            [ "$libre" -ge 28 ] || attention "il faut environ 28 Go libres pour $MODELE (24 Go plus une marge) ; libérez de la place (ollama list, ollama rm …) si le téléchargement échoue."
            info "Téléchargement de $MODELE (environ 24 Go)…"
            ollama pull "$MODELE"
        fi
        memoire=$(awk '/^MemTotal/ {print int($2 / 1048576)}' /proc/meminfo)
        [ "$memoire" -ge 28 ] || [ "$MODELE" != qwen3.6:35b-a3b ] \
            || attention "$MODELE garde ses experts en mémoire vive : prévoir 32 Go (ici $memoire Go)."
        anciens=$(ollama list | awk 'NR > 1 {print $1}' | grep -vx "$MODELE" || true)
        if [ -n "$anciens" ]; then
            info "Autres modèles installés, à supprimer s'ils ne servent plus (ollama rm NOM) :"
            printf '%s\n' "$anciens" | sed 's/^/      /'
        fi
    fi
fi

# ---------------------------------------------------------------- Forgejo
mkdir -p "$CONFIG_DIR"
chmod 700 "$CONFIG_DIR"
JETON=""
WEB_JETON=""
WEB_ADRESSE=127.0.0.1:7878
declare -A JETONS=()
if [ -f "$ENV_FILE" ]; then
    . "$ENV_FILE"
    JETON=${ORCHESTRATIX_FORGEJO_TOKEN:-}
    WEB_JETON=${ORCHESTRATIX_WEB_JETON:-}
    WEB_ADRESSE=${ORCHESTRATIX_WEB_ADRESSE:-$WEB_ADRESSE}
    for agent in "${AGENTS[@]}"; do
        variable=ORCHESTRATIX_FORGEJO_TOKEN_${agent#*:}
        JETONS[${agent#*:}]=${!variable:-}
    done
fi

if [ "$AVEC_FORGEJO" = 1 ]; then
    etape "Forgejo"
    compose() { "${DOCKER[@]}" compose -f "$COMPOSE_FILE" "$@"; }
    fj() { "${DOCKER[@]}" exec -u git orchestratix-forgejo forgejo "$@"; }

    compose up -d --quiet-pull forgejo
    attendre "$FORGEJO_URL/api/healthz" 180 || echec "Forgejo ne démarre pas (docker logs orchestratix-forgejo)."
    info "Forgejo $(curl -fsS "$FORGEJO_URL/api/v1/version" | champ version) sur $FORGEJO_URL"

    existe() { fj admin user list 2>/dev/null | awk 'NR > 1 {print $2}' | grep -x "$1" >/dev/null; }
    creer_compte() {
        local nom=$1; shift
        if existe "$nom"; then
            info "Compte $nom : déjà présent."
            return
        fi
        local mdp
        mdp=$(openssl rand -base64 18)
        fj admin user create --username "$nom" --password "$mdp" --email "$nom@orchestratix.local" \
            --must-change-password=false "$@" >/dev/null
        touch "$PASSWORD_FILE" && chmod 600 "$PASSWORD_FILE"
        printf '%s %s\n' "$nom" "$mdp" >>"$PASSWORD_FILE"
        info "Compte $nom créé (mot de passe dans $PASSWORD_FILE)."
    }
    creer_compte "$UTILISATEUR" --admin
    for agent in "${AGENTS[@]}"; do
        creer_compte "${agent%%:*}"
    done

    jeton_valide() {
        [ -n "$1" ] && curl -fsS -o /dev/null -H "Authorization: token $1" "$FORGEJO_URL/api/v1/repos/search?limit=1"
    }
    nouveau_jeton() {
        fj admin user generate-access-token --username "$1" --token-name "orchestratix-$(date +%s)" \
            --scopes "$2" --raw | tail -n 1 | tr -d '[:space:]'
    }
    if jeton_valide "$JETON"; then
        info "Jeton de $UTILISATEUR : valide."
    else
        JETON=$(nouveau_jeton "$UTILISATEUR" "write:repository,write:issue,write:user")
        info "Jeton de $UTILISATEUR créé."
    fi
    for agent in "${AGENTS[@]}"; do
        compte=${agent%%:*}
        suffixe=${agent#*:}
        if jeton_valide "${JETONS[$suffixe]:-}"; then
            info "Jeton de $compte : valide."
        else
            JETONS[$suffixe]=$(nouveau_jeton "$compte" "write:repository,write:issue")
            info "Jeton de $compte créé."
        fi
    done

    api() {
        # api MÉTHODE CHEMIN [JSON] : affiche le code HTTP, la réponse va dans $REPONSE.
        local corps=()
        [ $# -lt 3 ] || corps=(-H "Content-Type: application/json" --data "$3")
        curl -sS -o "$REPONSE" -w '%{http_code}' -X "$1" -H "Authorization: token $JETON" \
            "${corps[@]}" "$FORGEJO_URL/api/v1$2"
    }

    etape "Dépôt $UTILISATEUR/$DEPOT"
    if [ "$(api GET "/repos/$UTILISATEUR/$DEPOT")" = 200 ]; then
        info "Déjà présent."
    else
        code=$(api POST /user/repos "{\"name\": \"$DEPOT\", \"private\": true, \"auto_init\": true,
            \"default_branch\": \"main\", \"description\": \"Projet de l'équipe d'agents Orchestratix\"}")
        [ "$code" = 201 ] || echec "création du dépôt : $code $(cat "$REPONSE")"
        # Projet Godot 4 minimal : le développeur et le testeur s'y repèrent.
        projet=$(printf '; Projet Godot créé par Orchestratix.\nconfig_version=5\n\n[application]\n\nconfig/name="%s"\nconfig/features=PackedStringArray("4.7")\n' "$DEPOT" | base64 -w0)
        code=$(api POST "/repos/$UTILISATEUR/$DEPOT/contents/project.godot" \
            "{\"content\": \"$projet\", \"branch\": \"main\", \"message\": \"Projet Godot 4 vide\"}")
        [ "$code" = 201 ] || echec "ajout de project.godot : $code $(cat "$REPONSE")"
        info "Créé (privé), avec un projet Godot 4 vide."
    fi
    api PATCH "/repos/$UTILISATEUR/$DEPOT" '{"has_actions": true}' >/dev/null
    for agent in "${AGENTS[@]}"; do
        compte=${agent%%:*}
        code=$(api PUT "/repos/$UTILISATEUR/$DEPOT/collaborators/$compte" '{"permission": "write"}')
        [ "$code" = 204 ] || attention "$compte n'a pas pu être ajouté au dépôt ($code)."
    done
    info "Comptes des agents : droit d'écriture sur le dépôt."

    etape "Exécuteur de CI"
    mkdir -p "$RUNNER_DIR"
    if [ ! -f "$RUNNER_DIR/config.yml" ]; then
        secret=$(openssl rand -hex 20)
        uuid=$(fj forgejo-cli actions register --name orchestratix --secret "$secret" | tail -n 1 | tr -d '[:space:]')
        [ -n "$uuid" ] || echec "inscription de l'exécuteur impossible."
        umask 077
        cat >"$RUNNER_DIR/config.yml" <<EOF
# Exécuteur Forgejo Actions d'Orchestratix (écrit par installer.sh).
log:
  level: info
runner:
  capacity: 1
  timeout: 1h
  labels:
    - "docker:docker://node:22-bookworm"
server:
  connections:
    forgejo:
      url: $FORGEJO_URL/
      uuid: $uuid
      token: $secret
container:
  # Les conteneurs des tests joignent Forgejo sur 127.0.0.1:3000.
  network: host
  # Ne pas donner le Docker de la machine aux tests.
  docker_host: "-"
EOF
        umask 022
        info "Exécuteur inscrit."
    fi
    compose up -d --quiet-pull runner
    sleep 5
    if [ "$("${DOCKER[@]}" inspect -f '{{.State.Running}}' orchestratix-runner 2>/dev/null)" = true ]; then
        info "Exécuteur démarré."
    else
        attention "l'exécuteur ne tourne pas : docker logs orchestratix-runner"
    fi
fi

# ---------------------------------------------------------------- Environnement
etape "Variables d'environnement"
if [ -z "$WEB_JETON" ]; then
    WEB_JETON=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
fi
umask 077
cat >"$ENV_FILE" <<EOF
# Réglages d'Orchestratix (écrit par installer.sh).
export ORCHESTRATIX_OLLAMA_URL=http://127.0.0.1:11434
export ORCHESTRATIX_FORGEJO_URL=$FORGEJO_URL
export ORCHESTRATIX_FORGEJO_TOKEN=$JETON
export ORCHESTRATIX_MODELE=$MODELE
# Tokens de réflexion avant chaque réponse (0 : réponse directe, plus rapide).
export ORCHESTRATIX_REFLEXION=${ORCHESTRATIX_REFLEXION:-4096}
export ORCHESTRATIX_DEPOT=$UTILISATEUR/$DEPOT
# Page web du service orchestratixd (deploy/acces-distant/wireguard.sh
# la met sur l'adresse du VPN).
export ORCHESTRATIX_WEB_ADRESSE=$WEB_ADRESSE
export ORCHESTRATIX_WEB_JETON=$WEB_JETON
# Sources d'Orchestratix (bouton « Mettre à jour » de la page web).
export ORCHESTRATIX_SOURCES=$ROOT
EOF
for agent in "${AGENTS[@]}"; do
    suffixe=${agent#*:}
    printf 'export ORCHESTRATIX_FORGEJO_TOKEN_%s=%s\n' "$suffixe" "${JETONS[$suffixe]:-}" >>"$ENV_FILE"
done
umask 022
ligne="[ -f \"$ENV_FILE\" ] && . \"$ENV_FILE\""
grep -xF "$ligne" "$HOME/.bashrc" >/dev/null 2>/dev/null || printf '\n# Orchestratix\n%s\n' "$ligne" >>"$HOME/.bashrc"
. "$ENV_FILE"
info "$ENV_FILE (chargé par ~/.bashrc)"

# ---------------------------------------------------------------- Service de fond
etape "Service orchestratixd"
UNIT_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
mkdir -p "$UNIT_DIR"
sed "s#@BIN_DIR@#$BIN_DIR#g" "$ROOT/deploy/acces-distant/orchestratixd.service" \
    >"$UNIT_DIR/orchestratixd.service"
if systemctl --user daemon-reload 2>/dev/null; then
    systemctl --user enable --quiet orchestratixd.service
    systemctl --user restart orchestratixd.service \
        || attention "orchestratixd ne démarre pas : journalctl --user -u orchestratixd"
    info "Service actif ; page web sur http://$WEB_ADRESSE"
else
    attention "systemd utilisateur indisponible : lancez orchestratixd à la main."
fi

# ---------------------------------------------------------------- Workflow de tests
if [ "$AVEC_FORGEJO" = 1 ]; then
    etape "Workflow de tests Godot"
    sortie=$("$ORCH" depot preparer "$UTILISATEUR/$DEPOT" 2>&1) || echec "$sortie"
    numero=$(printf '%s' "$sortie" | sed -n 's/.*Pull request n° \([0-9]*\) ouverte.*/\1/p')
    if [ -n "$numero" ]; then
        code=$(api POST "/repos/$UTILISATEUR/$DEPOT/pulls/$numero/merge" '{"Do": "merge"}')
        [ "$code" = 200 ] || echec "fusion du workflow : $code $(cat "$REPONSE")"
        info "Workflow ajouté au dépôt (pull request n° $numero fusionnée)."
    else
        info "$sortie"
    fi
fi

# ---------------------------------------------------------------- Fin
etape "Terminé"
cat <<EOF
    Forgejo      $FORGEJO_URL  (comptes et mots de passe : $PASSWORD_FILE)
    Dépôt        $FORGEJO_URL/$UTILISATEUR/$DEPOT
    Commande     $ORCH
    Interface    menu des applications › Orchestratix (ou orchestratix-bureau)
    Téléphone    deploy/acces-distant/wireguard.sh --hote ADRESSE_DE_LA_BOX

    Ouvrez un nouveau terminal, puis par exemple :
      orchestratix modeles
      orchestratix objectif "Un pong à deux joueurs avec un score" --depot $UTILISATEUR/$DEPOT
      orchestratix equipe
EOF
[ "$RECONNEXION" = 0 ] || attention "déconnectez-vous puis reconnectez-vous pour utiliser docker sans sudo."
