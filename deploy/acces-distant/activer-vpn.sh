#!/usr/bin/env bash
# Active le VPN WireGuard d'Orchestratix (accès depuis le téléphone) et le
# relance à chaque démarrage de la machine. Créez-le d'abord avec
# wireguard.sh --hote ADRESSE.
set -euo pipefail
INTERFACE=orchestratix
sudo test -f "/etc/wireguard/$INTERFACE.conf" \
    || { echo "Erreur : VPN pas encore créé : lancez d'abord deploy/acces-distant/wireguard.sh --hote ADRESSE." >&2; exit 1; }
sudo systemctl enable --now --quiet "wg-quick@$INTERFACE"
# La page web écoute sur l'adresse du VPN : le service la reprend dans les
# 10 secondes ; on le relance pour ne pas attendre.
systemctl --user restart orchestratixd.service 2>/dev/null || true
echo "VPN activé : la page est joignable depuis le téléphone (tunnel WireGuard allumé)."
