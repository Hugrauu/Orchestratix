---
nom: securite-gdscript
description: Repérer le code GDScript dangereux
roles: relecteur, responsable-qualite
projet: godot
---
À signaler comme bloquant dans un petit jeu :
- OS.execute, OS.create_process, OS.shell_open : le jeu n'a pas à lancer de programme ;
- FileAccess ou DirAccess hors de res:// et user:// (chemins absolus, « .. ») ;
- HTTPRequest, StreamPeerTCP, PacketPeerUDP, WebSocketPeer sans exigence réseau ;
- load ou ResourceLoader.load d'un chemin venu de l'extérieur, Expression.execute sur un texte saisi ;
- jetons, mots de passe ou adresses de serveur écrits dans le code.
