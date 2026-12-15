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
# modèle, Forgejo et son exécuteur de CI (Docker), SearXNG pour la
# recherche web des agents (Docker), comptes,
# jetons, dépôt de jeu prêt pour les agents, variables d'environnement,
# service orchestratixd et VPN WireGuard pour le téléphone.
#
# Changer de machine : deploy/sauvegarde/sauvegarder.sh sur l'ancienne,
# puis ./installer.sh --restaurer ARCHIVE sur la nouvelle.
#
# Relancer le script ne perd aucun réglage : ~/.config/orchestratix/config.toml
# (modèles, adresses, versions de Godot et GUT, limites) est créé une fois
# puis gardé ; dans ~/.config/orchestratix/env (jetons), les lignes ajoutées
# à la main sont gardées, ainsi que le dépôt courant.

# Lancé avec « sh installer.sh » (dash sous Ubuntu) : on se relance sous bash.
if [ -z "${BASH_VERSION:-}" ]; then
    exec bash "$0" "$@"
fi
set -euo pipefail

ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
CONFIG_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/orchestratix
ENV_FILE=$CONFIG_DIR/env
# Réglages (modèles, adresses, versions) : le fichier de l'utilisateur, ou
# celui par défaut livré avec les sources (« orchestratix config »).
CONFIG_FILE=${ORCHESTRATIX_CONFIG:-$CONFIG_DIR/config.toml}
CONFIG_DEFAUT=$ROOT/crates/orchestratix-config/config.toml
PASSWORD_FILE=$CONFIG_DIR/forgejo-mots-de-passe
COMPOSE_FILE=$ROOT/deploy/forgejo/compose.yml
RUNNER_DIR=$ROOT/deploy/forgejo/runner
SEARXNG_COMPOSE=$ROOT/deploy/searxng/compose.yml
SEARXNG_SECRET_FILE=$CONFIG_DIR/searxng-secret
BIN_DIR=$HOME/.local/bin
ORCH=$BIN_DIR/orchestratix

UTILISATEUR=${USER:-$(id -un)}
# Un compte Forgejo par agent : « compte:SUFFIXE » où SUFFIXE complète
# ORCHESTRATIX_FORGEJO_TOKEN_SUFFIXE.
AGENTS=(developpeur:DEVELOPPEUR relecteur:RELECTEUR testeur:TESTEUR integrateur:INTEGRATEUR
    chef-de-projet:CHEF game-designer:GAME_DESIGNER architecte:ARCHITECTE
    responsable-dev:RESPONSABLE_DEV menage:MENAGE)
DEPOT=jeu
# Modèle des agents : celui de config.toml (lu après la compilation), sauf
# --modele.
MODELE=""
# Ollama place les experts en mémoire vive depuis la 0.30.
OLLAMA_MINI=0.30.0
AVEC_OLLAMA=1
AVEC_MODELE=1
AVEC_FORGEJO=1
AVEC_INTERFACE=1
AVEC_GODOT=1
# Recherche web en lecture seule des agents : vide = garder le choix déjà
# fait (oui à la première installation).
AVEC_RECHERCHE=""
# Godot local, pour le banc d'essai des modèles (benchmark/) et pour lancer
# le jeu : même version que la CI des agents (godot.version de config.toml).
GODOT_DIR=${XDG_DATA_HOME:-$HOME/.local/share}/godot
# Adresse publique de la box pour le VPN du téléphone (retenue ensuite).
HOTE=""
RESTAURER=""
ECRASER=0
# Choisis sur la ligne de commande : priment sur les réglages existants.
MODELE_DONNE=0
DEPOT_DONNE=0
UTILISATEUR_DONNE=0

# Valeur « section.cle » de config.toml, sinon du fichier par défaut.
# (Lecture simple : une clé par ligne, comme dans le fichier livré.)
config_lire() {
    local section=${1%%.*} cle=${1#*.} fichier valeur
    for fichier in "$CONFIG_FILE" "$CONFIG_DEFAUT"; do
        [ -f "$fichier" ] || continue
        if valeur=$(awk -v s="[$section]" -v k="$cle" '
            /^[[:space:]]*\[/ { dans = ($1 == s); next }
            dans && $1 == k && $2 == "=" {
                sub(/^[^=]*=[[:space:]]*/, ""); sub(/[[:space:]]+#.*$/, "")
                gsub(/^"|"$/, ""); print; trouve = 1; exit
            }
            END { exit !trouve }' "$fichier"); then
            printf '%s\n' "$valeur"
            return 0
        fi
    done
    return 1
}

# Port d'une adresse http://hote:port/…
port_de() {
    local reste=${1#*://}
    reste=${reste%%/*}
    case "$reste" in
        *:*) printf '%s\n' "${reste##*:}" ;;
        *) printf '80\n' ;;
    esac
}

aide() {
    cat <<EOF
Usage : ./installer.sh [options]

  --utilisateur NOM   compte Forgejo administrateur (défaut : $UTILISATEUR)
  --depot NOM         dépôt de jeu à créer pour les agents (défaut : $DEPOT)
  --modele NOM        modèle Ollama à télécharger et à donner aux agents (sans
                      cette option : celui de config.toml ; il n'est téléchargé
                      que si aucun modèle n'est installé)
  --sans-ollama       ne pas installer ni configurer Ollama
  --sans-modele       ne pas télécharger le modèle
  --sans-forgejo      ne pas déployer Forgejo ni l'exécuteur de CI
  --sans-interface    ne pas installer la fenêtre orchestratix-bureau
  --sans-godot        ne pas installer Godot $(config_lire godot.version) dans ~/.local/bin/godot
  --sans-recherche-web couper la recherche web des agents (SearXNG) ; retenu
                      jusqu'à --recherche-web
  --recherche-web     rouvrir la recherche web des agents
  --hote ADRESSE      adresse publique de la box : crée le VPN WireGuard du
                      téléphone (retenue pour les fois suivantes)
  --restaurer FICHIER reprendre une sauvegarde de deploy/sauvegarde/sauvegarder.sh
                      (changement de machine)
  --ecraser           avec --restaurer : remplacer les données déjà présentes
  --aide              afficher cette aide
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --utilisateur) UTILISATEUR=$2; UTILISATEUR_DONNE=1; shift ;;
        --depot) DEPOT=$2; DEPOT_DONNE=1; shift ;;
        --modele) MODELE=$2; MODELE_DONNE=1; shift ;;
        --hote) HOTE=$2; shift ;;
        --restaurer) RESTAURER=$2; shift ;;
        --ecraser) ECRASER=1 ;;
        --sans-ollama) AVEC_OLLAMA=0 ;;
        --sans-modele) AVEC_MODELE=0 ;;
        --sans-forgejo) AVEC_FORGEJO=0 ;;
        --sans-interface) AVEC_INTERFACE=0 ;;
        --sans-godot) AVEC_GODOT=0 ;;
        --sans-recherche-web) AVEC_RECHERCHE=0 ;;
        --recherche-web) AVEC_RECHERCHE=1 ;;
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
if [ -n "$RESTAURER" ]; then
    [ -f "$RESTAURER" ] || echec "sauvegarde introuvable : $RESTAURER"
    RESTAURER=$(cd "$(dirname "$RESTAURER")" && pwd)/$(basename "$RESTAURER")
fi
# Étapes impossibles à faire par le script : rappelées à la fin.
A_LA_MAIN=()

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
if [ "$AVEC_FORGEJO" = 1 ] || [ "$AVEC_RECHERCHE" != 0 ] || [ -n "$RESTAURER" ]; then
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

# ---------------------------------------------------------------- Restauration
if [ -n "$RESTAURER" ]; then
    options=()
    [ "$ECRASER" = 0 ] || options+=(--ecraser)
    "$ROOT/deploy/sauvegarde/restaurer.sh" "$RESTAURER" "${options[@]}"
fi

# Réglages existants (installation précédente ou sauvegarde restaurée).
mkdir -p "$CONFIG_DIR"
chmod 700 "$CONFIG_DIR"
# Compétences personnelles des agents (voir « orchestratix competences »).
mkdir -p "$CONFIG_DIR/skills"
JETON=""
WEB_JETON=""
DEPOT_COMPLET=""
declare -A JETONS=()
# Première installation : ni config.toml, ni ancien réglage de la recherche
# web dans le fichier env (d'avant config.toml).
PREMIERE_INSTALLATION=1
[ ! -f "$CONFIG_FILE" ] || PREMIERE_INSTALLATION=0
if [ -f "$ENV_FILE" ]; then
    . "$ENV_FILE"
    JETON=${ORCHESTRATIX_FORGEJO_TOKEN:-}
    WEB_JETON=${ORCHESTRATIX_WEB_JETON:-}
    [ "$DEPOT_DONNE" = 1 ] || DEPOT_COMPLET=${ORCHESTRATIX_DEPOT:-}
    [ -n "$HOTE" ] || HOTE=${ORCHESTRATIX_VPN_HOTE:-}
    [ -z "${ORCHESTRATIX_RECHERCHE_WEB+x}" ] || PREMIERE_INSTALLATION=0
    for agent in "${AGENTS[@]}"; do
        variable=ORCHESTRATIX_FORGEJO_TOKEN_${agent#*:}
        JETONS[${agent#*:}]=${!variable:-}
    done
fi
# VPN créé avant que l'adresse de la box soit retenue : on la relit dans
# la configuration du téléphone.
if [ -z "$HOTE" ] && [ -f "$CONFIG_DIR/wireguard/telephone.conf" ]; then
    HOTE=$(sed -n 's/^Endpoint = \(.*\):[0-9]*$/\1/p' "$CONFIG_DIR/wireguard/telephone.conf" | head -n 1)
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

# ---------------------------------------------------------------- Réglages
etape "Réglages"
# Créé une seule fois (en reprenant les réglages de l'ancien fichier env),
# puis gardé tel quel.
"$ORCH" config creer | sed 's/^/    /'
[ "$MODELE_DONNE" = 1 ] || MODELE=$(config_lire modeles.defaut)
GODOT_VERSION=$(config_lire godot.version)
OLLAMA_URL=$(config_lire ollama.url)
FORGEJO_URL=$(config_lire forgejo.url)
FORGEJO_URL=${FORGEJO_URL%/}
SEARXNG_URL=$(config_lire recherche_web.url)
SEARXNG_URL=${SEARXNG_URL%/}
WEB_ADRESSE=$(config_lire page_web.adresse)
# Ports de Forgejo et de SearXNG dans Docker (deploy/*/compose.yml).
FORGEJO_PORT=$(port_de "$FORGEJO_URL")
SEARXNG_PORT=$(port_de "$SEARXNG_URL")
export FORGEJO_PORT SEARXNG_PORT
if [ -z "$AVEC_RECHERCHE" ]; then
    if [ "$PREMIERE_INSTALLATION" = 1 ] || [ "$(config_lire recherche_web.active)" = true ]; then
        AVEC_RECHERCHE=1
    else
        AVEC_RECHERCHE=0
    fi
fi
info "$CONFIG_FILE (orchestratix config pour tout voir)"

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
    attendre "$OLLAMA_URL/api/version" 60 || echec "Ollama ne répond pas sur $OLLAMA_URL (journalctl -u ollama)."
    info "Ollama $(curl -fsS "$OLLAMA_URL/api/version" | champ version)"
    if [ "$AVEC_MODELE" = 1 ]; then
        installes=$(ollama list | awk 'NR > 1 {print $1}')
        if printf '%s\n' "$installes" | grep -x "$MODELE" >/dev/null; then
            info "Modèle $MODELE déjà présent."
        elif [ "$MODELE_DONNE" = 0 ] && [ -n "$installes" ]; then
            # Des modèles sont déjà là : on ne télécharge pas le modèle par
            # défaut dans le dos du chef d'orchestre, on garde le premier installé.
            ancien=$MODELE
            MODELE=$(printf '%s\n' "$installes" | head -n 1)
            attention "$ancien n'est pas installé : les agents prennent $MODELE. Pour en changer : onglet « Modèles » de la page web, liste « Modèle » de la fenêtre, ou orchestratix modele choisir NOM. Pour télécharger un autre modèle : ./installer.sh --modele NOM."
        else
            # Le modèle va dans le dossier d'Ollama (service systemd) ou dans ~/.ollama.
            dossier=/usr/share/ollama/.ollama
            [ -d "$dossier" ] || dossier=$HOME
            libre=$(df -Pk "$dossier" | awk 'NR == 2 {print int($4 / 1048576)}')
            info "Espace libre pour les modèles : $libre Go."
            [ "$libre" -ge 28 ] || attention "un modèle de 20 à 35 milliards de paramètres pèse 15 à 25 Go ; libérez de la place (ollama list, ollama rm …) si le téléchargement de $MODELE échoue."
            info "Téléchargement de $MODELE…"
            ollama pull "$MODELE"
        fi
        memoire=$(awk '/^MemTotal/ {print int($2 / 1048576)}' /proc/meminfo)
        [ "$memoire" -ge 28 ] \
            || attention "les gros modèles (mélanges d'experts) gardent leurs experts en mémoire vive : prévoir 32 Go (ici $memoire Go)."
        autres=$(ollama list | awk 'NR > 1 {print $1}' | grep -vx "$MODELE" || true)
        if [ -n "$autres" ]; then
            info "Modèle des agents : $MODELE. Autres modèles installés (au choix dans l'onglet « Modèles » ; ollama rm NOM pour en supprimer un) :"
            printf '%s\n' "$autres" | sed 's/^/      /'
        fi
    fi
fi

# ---------------------------------------------------------------- Forgejo
if [ "$AVEC_FORGEJO" = 1 ]; then
    etape "Forgejo"
    compose() { "${DOCKER[@]}" compose -f "$COMPOSE_FILE" "$@"; }
    fj() { "${DOCKER[@]}" exec -u git orchestratix-forgejo forgejo "$@"; }

    compose up -d --quiet-pull forgejo
    attendre "$FORGEJO_URL/api/healthz" 180 || echec "Forgejo ne démarre pas (docker logs orchestratix-forgejo)."
    info "Forgejo $(curl -fsS "$FORGEJO_URL/api/v1/version" | champ version) sur $FORGEJO_URL"

    # Compte administrateur : celui du jeton déjà en place (sauvegarde
    # restaurée, ou nom de session différent sur la nouvelle machine).
    if [ "$UTILISATEUR_DONNE" = 0 ] && [ -n "$JETON" ]; then
        proprietaire=$(curl -fsS -H "Authorization: token $JETON" "$FORGEJO_URL/api/v1/user" 2>/dev/null \
            | champ login 2>/dev/null || true)
        [ -z "$proprietaire" ] || UTILISATEUR=$proprietaire
    fi
    [ -n "$DEPOT_COMPLET" ] || DEPOT_COMPLET=$UTILISATEUR/$DEPOT
    DEPOT=${DEPOT_COMPLET#*/}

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

    etape "Dépôt $DEPOT_COMPLET"
    if [ "$(api GET "/repos/$DEPOT_COMPLET")" = 200 ]; then
        info "Déjà présent."
    elif [ "${DEPOT_COMPLET%%/*}" != "$UTILISATEUR" ]; then
        echec "le dépôt courant $DEPOT_COMPLET n'existe plus : choisissez-en un autre avec --depot NOM."
    else
        code=$(api POST /user/repos "{\"name\": \"$DEPOT\", \"private\": true, \"auto_init\": true,
            \"default_branch\": \"main\", \"description\": \"Projet de l'équipe d'agents Orchestratix\"}")
        [ "$code" = 201 ] || echec "création du dépôt : $code $(cat "$REPONSE")"
        # Projet Godot 4 minimal : le développeur et le testeur s'y repèrent.
        projet=$(printf '; Projet Godot créé par Orchestratix.\nconfig_version=5\n\n[application]\n\nconfig/name="%s"\nconfig/features=PackedStringArray("%s")\n' \
            "$DEPOT" "$(printf '%s' "$GODOT_VERSION" | cut -d. -f1-2)" | base64 -w0)
        code=$(api POST "/repos/$DEPOT_COMPLET/contents/project.godot" \
            "{\"content\": \"$projet\", \"branch\": \"main\", \"message\": \"Projet Godot 4 vide\"}")
        [ "$code" = 201 ] || echec "ajout de project.godot : $code $(cat "$REPONSE")"
        info "Créé (privé), avec un projet Godot 4 vide."
    fi
    api PATCH "/repos/$DEPOT_COMPLET" '{"has_actions": true}' >/dev/null
    for agent in "${AGENTS[@]}"; do
        compte=${agent%%:*}
        code=$(api PUT "/repos/$DEPOT_COMPLET/collaborators/$compte" '{"permission": "write"}')
        [ "$code" = 204 ] || attention "$compte n'a pas pu être ajouté au dépôt ($code)."
    done
    info "Comptes des agents : droit d'écriture sur le dépôt."
    # Les questions des agents deviennent des tickets « question » assignés au
    # compte du chef d'orchestre ($UTILISATEUR, propriétaire du dépôt) : il y répond en
    # commentaire. Orchestratix crée aussi l'étiquette à la synchronisation.
    if [ "$(api GET "/repos/$DEPOT_COMPLET/labels?limit=100")" = 200 ] \
        && grep -q '"name":"question"' "$REPONSE"; then
        info "Étiquette question : déjà présente."
    else
        code=$(api POST "/repos/$DEPOT_COMPLET/labels" '{"name": "question", "color": "#d876e3",
            "description": "Question d'"'"'un agent au chef d'"'"'orchestre : répondre en commentaire, la réponse est transmise à l'"'"'agent"}')
        [ "$code" = 201 ] || attention "étiquette question non créée ($code) : la synchronisation réessaiera."
        [ "$code" != 201 ] || info "Étiquette question créée : les questions des agents seront assignées à $UTILISATEUR."
    fi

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
  # Les conteneurs des tests joignent Forgejo à la même adresse ($FORGEJO_URL).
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

# ---------------------------------------------------------------- Recherche web
# Les agents se documentent sur le web (lecture seule) par un SearXNG
# local : seules leurs requêtes sortent, et c'est noté dans le ticket.
RECHERCHE_WEB=non
if [ "$AVEC_RECHERCHE" = 1 ]; then
    etape "Recherche web (SearXNG)"
    if [ ! -s "$SEARXNG_SECRET_FILE" ]; then
        (umask 077 && openssl rand -hex 32 >"$SEARXNG_SECRET_FILE")
    fi
    SEARXNG_SECRET=$(cat "$SEARXNG_SECRET_FILE") \
        "${DOCKER[@]}" compose -f "$SEARXNG_COMPOSE" up -d --quiet-pull
    if attendre "$SEARXNG_URL/healthz" 120; then
        RECHERCHE_WEB=$SEARXNG_URL
        if curl -fsS "$SEARXNG_URL/search?q=godot&format=json" | grep -q '"results"'; then
            info "SearXNG sur $SEARXNG_URL : recherche d'essai réussie."
        else
            attention "SearXNG répond mais la recherche d'essai a échoué (orchestratix outils --essai godot)."
        fi
    else
        RECHERCHE_WEB=$SEARXNG_URL
        attention "SearXNG ne démarre pas : docker logs orchestratix-searxng"
    fi
else
    etape "Recherche web coupée (--sans-recherche-web)"
    if "${DOCKER[@]}" inspect orchestratix-searxng >/dev/null 2>&1; then
        SEARXNG_SECRET=x "${DOCKER[@]}" compose -f "$SEARXNG_COMPOSE" down >/dev/null 2>&1 || true
        info "SearXNG arrêté."
    fi
fi

# ---------------------------------------------------------------- Environnement
etape "Réglages et jetons"
# Ce que l'installation a décidé va dans config.toml ; le reste du fichier
# (modèles par rôle, réflexion, limites…) n'est pas touché.
"$ORCH" config modifier modeles.defaut "$MODELE" >/dev/null
if [ "$AVEC_RECHERCHE" = 1 ]; then
    "$ORCH" config modifier recherche_web.active oui >/dev/null
else
    "$ORCH" config modifier recherche_web.active non >/dev/null
fi
info "$CONFIG_FILE : modèle $MODELE, recherche web $([ "$AVEC_RECHERCHE" = 1 ] && echo active || echo coupée)."
if [ -z "$WEB_JETON" ]; then
    WEB_JETON=$(head -c 24 /dev/urandom | od -An -tx1 | tr -d ' \n')
fi
[ -n "$DEPOT_COMPLET" ] || DEPOT_COMPLET=$UTILISATEUR/$DEPOT
# Les réglages ajoutés à la main (journal…) sont gardés. Les anciens
# réglages passés dans config.toml (modèles, adresses, réflexion) sont
# retirés : « orchestratix config creer » les y a repris.
GERES='^export ORCHESTRATIX_(OLLAMA_URL|FORGEJO_URL|FORGEJO_TOKEN(_[A-Z_]+)?|MODELE(_[A-Z_]+)?|REFLEXION|DEPOT|WEB_ADRESSE|WEB_JETON|SOURCES|VPN_HOTE|RECHERCHE_WEB)='
AJOUTS=""
if [ -f "$ENV_FILE" ]; then
    AJOUTS=$(grep -E '^[[:space:]]*(export[[:space:]]+)?[A-Za-z_][A-Za-z0-9_]*=' "$ENV_FILE" | grep -Ev "$GERES" || true)
fi
umask 077
cat >"$ENV_FILE" <<EOF
# Jetons et projet en cours d'Orchestratix (écrit par installer.sh, qui
# garde les lignes ajoutées à la main en fin de fichier). Les autres
# réglages sont dans $CONFIG_FILE (orchestratix config).
export ORCHESTRATIX_FORGEJO_TOKEN=$JETON
export ORCHESTRATIX_DEPOT=$DEPOT_COMPLET
# Jeton d'entrée de la page web du service orchestratixd.
export ORCHESTRATIX_WEB_JETON=$WEB_JETON
# Sources d'Orchestratix (bouton « Mettre à jour » de la page web).
export ORCHESTRATIX_SOURCES=$ROOT
# Adresse publique de la box, pour le VPN du téléphone (--hote).
export ORCHESTRATIX_VPN_HOTE=$HOTE
EOF
for agent in "${AGENTS[@]}"; do
    suffixe=${agent#*:}
    printf 'export ORCHESTRATIX_FORGEJO_TOKEN_%s=%s\n' "$suffixe" "${JETONS[$suffixe]:-}" >>"$ENV_FILE"
done
if [ -n "$AJOUTS" ]; then
    printf '\n# Ajouté à la main (gardé par installer.sh).\n%s\n' "$AJOUTS" >>"$ENV_FILE"
    info "Réglages ajoutés à la main gardés : $(printf '%s\n' "$AJOUTS" | wc -l) ligne(s)."
fi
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
    # Le service tourne aussi quand personne n'est connecté sur le PC.
    loginctl show-user "$(id -un)" -p Linger 2>/dev/null | grep -q '=yes' \
        || sudo loginctl enable-linger "$(id -un)"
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
    sortie=$("$ORCH" depot preparer "$DEPOT_COMPLET" 2>&1) || echec "$sortie"
    numero=$(printf '%s' "$sortie" | sed -n 's/.*Pull request n° \([0-9]*\) ouverte.*/\1/p')
    if [ -n "$numero" ]; then
        code=$(api POST "/repos/$DEPOT_COMPLET/pulls/$numero/merge" '{"Do": "merge"}')
        [ "$code" = 200 ] || echec "fusion du workflow : $code $(cat "$REPONSE")"
        info "Workflow ajouté au dépôt (pull request n° $numero fusionnée)."
    else
        info "$sortie"
    fi
fi

# ---------------------------------------------------------------- VPN
# En dernier : les QR codes à scanner restent juste au-dessus du résumé.
IP_LOCALE=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p' || true)
if [ -n "$HOTE" ]; then
    etape "VPN du téléphone ($HOTE)"
    options=()
    # Téléphone déjà configuré (relance, ou sauvegarde restaurée avec les
    # mêmes clés) : rien à rescanner, on n'affiche pas les QR codes.
    if [ -f "$CONFIG_DIR/wireguard/telephone.conf" ]; then
        options+=(--sans-telephone)
        TELEPHONE_NEUF=0
    else
        TELEPHONE_NEUF=1
    fi
    if "$ROOT/deploy/acces-distant/wireguard.sh" --hote "$HOTE" "${options[@]}"; then
        . "$ENV_FILE"
        [ "$TELEPHONE_NEUF" = 0 ] || A_LA_MAIN+=("Téléphone : scannez les deux QR codes affichés plus haut (application WireGuard).")
        A_LA_MAIN+=("Box (si ce n'est pas déjà fait pour cette machine) : redirigez le port UDP 51820 vers ${IP_LOCALE:-ce PC} et donnez-lui un bail DHCP statique (dans l'interface d'administration de la box ; Freebox OS par exemple : Paramètres de la Freebox › Gestion des ports, et › DHCP › Baux statiques).")
    else
        attention "le VPN n'a pas pu être configuré (voir plus haut)."
        A_LA_MAIN+=("VPN : relancez ./installer.sh après avoir corrigé l'erreur affichée plus haut.")
    fi
else
    A_LA_MAIN+=("Téléphone (facultatif) : relancez ./installer.sh --hote ADRESSE_PUBLIQUE_DE_LA_BOX (IPv4 fixe ou nom de domaine fourni par la box, par exemple xxx.freeboxos.fr chez Free).")
fi

# ---------------------------------------------------------------- Fin
etape "Terminé"
cat <<EOF
    Forgejo      $FORGEJO_URL  (comptes et mots de passe : $PASSWORD_FILE)
    Dépôt        $FORGEJO_URL/$DEPOT_COMPLET
    Commande     $ORCH
    Interface    menu des applications › Orchestratix (ou orchestratix-bureau)
    Page web     http://$(config_lire page_web.adresse)
    Recherche    $RECHERCHE_WEB  (recherche web des agents : orchestratix outils)
    Réglages     $CONFIG_FILE  (orchestratix config)
    Sauvegarde   deploy/sauvegarde/sauvegarder.sh  (avant un changement de machine)

    Ouvrez un nouveau terminal, puis par exemple :
      orchestratix modeles
      orchestratix objectif "Un pong à deux joueurs avec un score" --depot $DEPOT_COMPLET
      orchestratix equipe
EOF
[ "$RECONNEXION" = 0 ] || A_LA_MAIN+=("Session : déconnectez-vous puis reconnectez-vous pour utiliser docker sans sudo.")
if [ ${#A_LA_MAIN[@]} -gt 0 ]; then
    etape "Reste à faire à la main (le script ne peut pas le faire)"
    n=1
    for tache in "${A_LA_MAIN[@]}"; do
        printf '\033[1;33m    %d. %s\033[0m\n' "$n" "$tache"
        n=$((n + 1))
    done
else
    etape "Rien à faire à la main."
fi
