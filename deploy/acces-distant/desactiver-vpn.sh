#!/usr/bin/env bash
# Coupe le VPN WireGuard d'Orchestratix : plus aucun accès depuis
# l'extérieur, y compris après un redémarrage. La configuration et les
# appareils sont gardés : activer-vpn.sh rallume tout.
set -euo pipefail
INTERFACE=orchestratix
sudo systemctl disable --now --quiet "wg-quick@$INTERFACE"
echo "VPN désactivé : la page web n'est plus joignable de l'extérieur."
echo "Pensez aussi à retirer la redirection du port UDP 51820 sur la box si c'est pour longtemps."
