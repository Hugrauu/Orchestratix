#!/usr/bin/env bash
# Accès à Orchestratix depuis le téléphone, par un VPN WireGuard direct
# entre le téléphone et ce PC : aucun service dans le cloud.
#
#   deploy/acces-distant/wireguard.sh --hote ADRESSE [--appareil NOM] [--port 51820]
#
# installer.sh --hote ADRESSE le lance pour vous. --sans-telephone n'affiche
# pas les QR codes (appareil déjà configuré).
#
# ADRESSE : l'adresse publique de votre box (IPv4 fixe, ou nom DynDNS
# fourni par la box, par exemple xxx.freeboxos.fr).
#
# Le script (relançable sans risque) :
#   1. installe wireguard-tools et qrencode ;
#   2. crée l'interface « orchestratix » (PC = 10.66.0.1) et la démarre à
#      chaque démarrage de la machine ;
#   3. ajoute l'appareil (10.66.0.2, .3…) et affiche sa configuration en QR
#      code, à scanner dans l'application WireGuard du téléphone ;
#   4. fait écouter la page web d'Orchestratix sur 10.66.0.1:7878, garde le
#      service actif même sans session ouverte, et affiche le lien d'entrée ;
#   5. rend Forgejo joignable dans le VPN (10.66.0.1:3000), par un relais qui
#      démarre et s'arrête avec le tunnel.
#
# À faire ensuite sur la box : rediriger le port UDP (51820) vers ce PC.

if [ -z "${BASH_VERSION:-}" ]; then
    exec bash "$0" "$@"
fi
set -euo pipefail

INTERFACE=orchestratix
RESEAU=10.66.0
PORT=51820
PORT_WEB=7878
PORT_FORGEJO=3000
HOTE=""
APPAREIL=telephone
TELEPHONE=1
CONFIG_DIR=${XDG_CONFIG_HOME:-$HOME/.config}/orchestratix
ENV_FILE=$CONFIG_DIR/env
CLIENTS_DIR=$CONFIG_DIR/wireguard
WG_DIR=/etc/wireguard
WG_CONF=$WG_DIR/$INTERFACE.conf

etape() { printf '\n\033[1;34m==> %s\033[0m\n' "$*"; }
info() { printf '    %s\n' "$*"; }
attention() { printf '\033[1;33m    Attention : %s\033[0m\n' "$*"; }
echec() { printf '\033[1;31mErreur : %s\033[0m\n' "$*" >&2; exit 1; }

aide() {
    sed -n '2,23p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --hote) HOTE=${2:-}; shift ;;
        --appareil) APPAREIL=${2:-}; shift ;;
        --port) PORT=${2:-}; shift ;;
        --sans-telephone) TELEPHONE=0 ;;
        --aide|-h|--help) aide; exit 0 ;;
        *) echo "Option inconnue : $1" >&2; aide >&2; exit 2 ;;
    esac
    shift
done

[ -n "$HOTE" ] || echec "indiquez l'adresse publique de votre box : --hote ADRESSE (voir --aide)."
# Une adresse locale (la box vue de la maison, le PC…) ne marche pas depuis
# la 4G : il faut l'adresse publique ou le nom DynDNS de la box.
case "$HOTE" in
    192.168.* | 10.* | 172.1[6-9].* | 172.2[0-9].* | 172.3[01].* | 127.* | localhost | *.local | *.lan | mafreebox.freebox.fr)
        echec "$HOTE est une adresse locale : donnez l'adresse publique de la box (Freebox : Paramètres › Nom de domaine, ou État de la Freebox › Internet › Adresse IPv4)." ;;
esac
[[ "$APPAREIL" =~ ^[a-zA-Z0-9_-]+$ ]] || echec "nom d'appareil invalide (lettres, chiffres, - et _)."
[[ "$PORT" =~ ^[0-9]+$ ]] || echec "port invalide : $PORT"
[ "$(id -u)" != 0 ] || echec "lancez ce script avec votre compte (il demandera sudo)."

# ---------------------------------------------------------------- Paquets
etape "Paquets"
manquants=()
command -v wg >/dev/null || manquants+=(wireguard-tools)
command -v qrencode >/dev/null || manquants+=(qrencode)
if [ ${#manquants[@]} -gt 0 ]; then
    sudo apt-get update -qq
    sudo apt-get install -y -qq "${manquants[@]}"
fi
info "WireGuard $(wg --version | awk '{print $2}')"

# ---------------------------------------------------------------- Interface du PC
etape "Interface WireGuard du PC"
sudo install -d -m 700 "$WG_DIR"
if ! sudo test -f "$WG_CONF"; then
    cle=$(wg genkey)
    sudo tee "$WG_CONF" >/dev/null <<EOF
# Écrit par Orchestratix (deploy/acces-distant/wireguard.sh).
[Interface]
Address = $RESEAU.1/24
ListenPort = $PORT
PrivateKey = $cle
EOF
    sudo chmod 600 "$WG_CONF"
    unset cle
    info "$WG_CONF créé."
else
    sudo sed -i "s/^ListenPort = .*/ListenPort = $PORT/" "$WG_CONF"
    info "$WG_CONF déjà là."
fi
CLE_PUBLIQUE_PC=$(sudo sed -n 's/^PrivateKey = //p' "$WG_CONF" | wg pubkey)

# ---------------------------------------------------------------- Appareil
etape "Appareil « $APPAREIL »"
mkdir -p "$CLIENTS_DIR"
chmod 700 "$CLIENTS_DIR"
CLIENT=$CLIENTS_DIR/$APPAREIL.conf
if [ ! -f "$CLIENT" ]; then
    # Première adresse libre après le PC.
    numero=2
    while sudo grep -q "^AllowedIPs = $RESEAU.$numero/32" "$WG_CONF"; do
        numero=$((numero + 1))
    done
    [ "$numero" -lt 255 ] || echec "plus d'adresse libre dans $RESEAU.0/24."
    cle=$(wg genkey)
    publique=$(printf '%s' "$cle" | wg pubkey)
    (
        umask 077
        cat >"$CLIENT" <<EOF
[Interface]
PrivateKey = $cle
Address = $RESEAU.$numero/32

[Peer]
PublicKey = $CLE_PUBLIQUE_PC
Endpoint = $HOTE:$PORT
# Seul le PC passe par le VPN : le reste du trafic du téléphone n'y touche pas.
AllowedIPs = $RESEAU.1/32
PersistentKeepalive = 25
EOF
    )
    sudo tee -a "$WG_CONF" >/dev/null <<EOF

[Peer]
# $APPAREIL
PublicKey = $publique
AllowedIPs = $RESEAU.$numero/32
EOF
    unset cle
    info "Ajouté : $RESEAU.$numero ($CLIENT)."
else
    # L'adresse de la box a pu changer depuis.
    sed -i "s/^Endpoint = .*/Endpoint = $HOTE:$PORT/" "$CLIENT"
    info "Déjà configuré ($CLIENT)."
fi

# ---------------------------------------------------------------- Démarrage
etape "Démarrage du VPN"
sudo systemctl enable --quiet "wg-quick@$INTERFACE"
sudo systemctl restart "wg-quick@$INTERFACE"
info "Interface $INTERFACE active ($RESEAU.1), démarrée avec la machine."
if command -v ufw >/dev/null && sudo ufw status | grep -q "^Status: active"; then
    sudo ufw allow "$PORT/udp" comment "WireGuard Orchestratix" >/dev/null
    sudo ufw allow in on "$INTERFACE" to any port "$PORT_WEB" proto tcp \
        comment "Page web Orchestratix" >/dev/null
    sudo ufw allow in on "$INTERFACE" to any port "$PORT_FORGEJO" proto tcp \
        comment "Forgejo Orchestratix" >/dev/null
    info "Pare-feu (ufw) : port $PORT/udp ouvert, page web et Forgejo ouverts au VPN seulement."
fi

# ---------------------------------------------------------------- Forgejo
etape "Forgejo dans le VPN"
DIR=$(cd "$(dirname "$0")" && pwd)
for unite in orchestratix-forgejo-vpn.socket orchestratix-forgejo-vpn.service; do
    sudo install -m 644 "$DIR/$unite" "/etc/systemd/system/$unite"
done
sudo systemctl daemon-reload
# Lié au tunnel : démarre avec lui, s'arrête avec lui.
sudo systemctl enable --quiet orchestratix-forgejo-vpn.socket
sudo systemctl restart orchestratix-forgejo-vpn.socket
info "Forgejo : http://$RESEAU.1:$PORT_FORGEJO depuis le téléphone (tunnel allumé)."

# ---------------------------------------------------------------- Page web
etape "Page web d'Orchestratix"
[ -f "$ENV_FILE" ] || echec "$ENV_FILE introuvable : lancez d'abord ./installer.sh."
. "$ENV_FILE"
[ -n "${ORCHESTRATIX_WEB_JETON:-}" ] || echec "pas de jeton dans $ENV_FILE : relancez ./installer.sh."
ADRESSE_WEB=$RESEAU.1:$PORT_WEB
if grep -q '^export ORCHESTRATIX_WEB_ADRESSE=' "$ENV_FILE"; then
    sed -i "s/^export ORCHESTRATIX_WEB_ADRESSE=.*/export ORCHESTRATIX_WEB_ADRESSE=$ADRESSE_WEB/" "$ENV_FILE"
else
    printf 'export ORCHESTRATIX_WEB_ADRESSE=%s\n' "$ADRESSE_WEB" >>"$ENV_FILE"
fi
# Le service tourne aussi quand personne n'est connecté sur le PC.
sudo loginctl enable-linger "$(id -un)"
systemctl --user restart orchestratixd.service \
    || attention "orchestratixd ne démarre pas : journalctl --user -u orchestratixd"
LIEN="http://$ADRESSE_WEB/entrer?jeton=$ORCHESTRATIX_WEB_JETON"
info "La page écoute sur http://$ADRESSE_WEB (dans le VPN seulement)."

if [ "$TELEPHONE" = 0 ]; then
    info "Appareil déjà configuré. Pour revoir ses QR codes : deploy/acces-distant/wireguard.sh --hote $HOTE"
    exit 0
fi

# ---------------------------------------------------------------- Téléphone
etape "Sur le téléphone"
cat <<EOF
    1. Installez l'application WireGuard (F-Droid, Play Store ou App Store).
    2. « + » › « Scanner un QR code », puis scannez celui-ci :
EOF
qrencode -t ansiutf8 <"$CLIENT"
cat <<EOF
    3. Activez le tunnel, puis scannez ce second QR code (lien d'entrée,
       à ouvrir une seule fois : le navigateur garde ensuite l'accès) :
EOF
qrencode -t ansiutf8 "$LIEN"
info "Lien : $LIEN"
info "Ensuite, la page est simplement http://$ADRESSE_WEB (à mettre en favori)."
info "Forgejo : http://$RESEAU.1:$PORT_FORGEJO (connectez-vous avec votre compte Forgejo)."

# ---------------------------------------------------------------- Box
etape "Sur la box (une seule fois)"
IP_LOCALE=$(ip -4 route get 1.1.1.1 2>/dev/null | sed -n 's/.* src \([0-9.]*\).*/\1/p' || true)
cat <<EOF
    Redirigez le port UDP $PORT vers ce PC (${IP_LOCALE:-son adresse locale}),
    dans l'interface de la box (« redirection de ports » ou « NAT/PAT »).
    Pour tester : coupez le wifi du téléphone (4G/5G), activez le tunnel et
    ouvrez http://$ADRESSE_WEB.

    Autre appareil : relancez avec --appareil NOM (par exemple --appareil portable).
EOF
