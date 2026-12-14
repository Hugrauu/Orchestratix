#!/usr/bin/env bash
# Coupe le VPN WireGuard d'Orchestratix : plus aucun accès depuis
# l'extérieur, y compris après un redémarrage. La configuration et les
# appareils sont gardés : activer-vpn.sh rallume tout.
set -euo pipefail
INTERFACE=orchestratix
sudo systemctl disable --now --quiet "wg-quick@$INTERFACE"
# Le relais de Forgejo s'arrête avec le tunnel ; il ne repart pas seul.
if systemctl cat orchestratix-forgejo-vpn.socket >/dev/null 2>&1; then
    sudo systemctl disable --now --quiet orchestratix-forgejo-vpn.socket
fi
echo "VPN désactivé : ni la page web ni Forgejo ne sont plus joignables de l'extérieur."
echo "Pensez aussi à retirer la redirection du port UDP 51820 sur la box si c'est pour longtemps."
