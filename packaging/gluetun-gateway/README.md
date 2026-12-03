# Un moteur via un Gluetun existant, les autres en direct

Cette intégration Linux conserve **une seule instance Hydranos** et le tunnel
Gluetun existant, y compris sa gestion par un compagnon externe. Elle ajoute un
réseau Docker **interne**, une interface dédiée au moteur et un contrôleur sur
l’hôte. Aucun profil ni secret VPN n’est importé dans Hydranos.

Le contrôleur nécessite root, Docker CLI, Python 3, `ip` et `nsenter` sur l’hôte.
Il utilise le binaire `iptables` de Gluetun pour respecter son backend netfilter.
Il ne crée ni ne redémarre de conteneur, ne change pas les routes par défaut et
ne vide pas les règles existantes. Il ne faut déployer qu’un contrôleur par paire
Hydranos/Gluetun : la chaîne `HYDRA_GATEWAY` et les priorités 79/80 sont réservées.
Les réseaux et adresses ci-dessous sont des exemples : vérifier les collisions.

## Réseau Docker

Créer un réseau bridge **internal**, IPv4 uniquement, nommé `hydranos-gateway`,
avec le sous-réseau `172.31.254.0/29`. Le déclarer `external: true` dans les deux
stacks. Conserver leurs réseaux existants comme réseaux de sortie par défaut.
Compose doit prendre en charge `interface_name` et `gw_priority`.

```yaml
# Ajouts à la stack Hydranos (conserver ports, volumes et autres options).
services:
  hydranos:
    networks:
      default:
        gw_priority: 100
      gateway:
        ipv4_address: 172.31.254.2
        interface_name: hgvpn1
networks:
  gateway:
    external: true
    name: hydranos-gateway
```

```yaml
# Ajouts à la stack Gluetun, conserver les services qui partagent son réseau.
services:
  gluetun:
    networks:
      default:
        gw_priority: 100
      gateway:
        ipv4_address: 172.31.254.3
networks:
  gateway:
    external: true
    name: hydranos-gateway
```

Ne pas utiliser `network_mode: service:gluetun` sur Hydranos : cela partagerait
la sortie VPN entre tous ses moteurs. Le réseau interne ne donne aucun accès
Internet autonome ; le contrôleur autorise uniquement la traversée vers
l’interface VPN de Gluetun. Le serveur DNS Gluetun doit écouter sur le port 53
de son adresse dédiée (le DNS intégré par défaut écoute sur toutes les adresses).

## Configuration Hydranos

Ajouter le moteur dans Nodes, puis configurer son interface et les DNS dans le
TOML. Ne pas sélectionner le mode global « Gluetun » : il signifie qu’Hydranos
partage l’espace réseau de Gluetun. Pour ce montage, conserver le mode direct,
armer le coupe-circuit et marquer explicitement les moteurs directs.

```toml
[network]
mode = "direct"
[network.interface_dns]
hgvpn1 = ["172.31.254.3"]

[daemon]
kill_switch = true

[race]
allow_direct = true
[hoard]
allow_direct = true

[[engine]]
name = "vpn1"
role = "hoard"
[engine.session]
bind_interface = "hgvpn1"
listen_port = 26991
allow_direct = false
enable_ipv6 = false
enable_lsd = false
```

Fusionner ces valeurs dans les sections existantes, ne pas les dupliquer.
`network.interface_dns` est appliqué au démarrage : les résolutions passent par
l’interface indiquée, sans repli sur le DNS de l’hôte même si la passerelle tombe.
Les DNS vides, loopback, multicast ou indéfinis sont refusés à la lecture.
Les moteurs directs conservent le résolveur de l’hôte.

## Contrôleur et port entrant

Copier `gateway.py` dans `/usr/local/lib/hydranos-gateway/`, adapter
`gateway.example.json` dans `/etc/hydranos-gateway.json` et installer l’unité
`hydranos-gateway.service`. Les deux fichiers sont administrés par root.
La configuration nomme les conteneurs, le réseau, ses adresses et l’interface VPN
réelle (`tun0` dans Gluetun). Vérifier que les priorités 79/80 et la table 19975
sont libres avant activation.

Le contrôleur réconcilie les règles toutes les cinq secondes, y compris après
une recréation de Gluetun par son compagnon. L’adresse de passerelle reste fixe ;
Hydranos garde son interface. Une coupure laisse le moteur VPN sans sortie, sans
modifier le chemin des moteurs directs. Une table IPv6 inaccessible empêche un
repli IPv6 ; cette première intégration transporte IPv4 uniquement.

`port: 0` active uniquement la sortie. Pour recevoir des pairs, réserver un port
VPN **inutilisé par les autres clients**, le configurer aussi comme
`listen_port` du moteur, puis renseigner ce numéro dans `port`. La redirection
TCP/UDP ne s’applique qu’aux paquets arrivant par l’interface VPN. Le contrôleur
ne réserve pas de port chez le fournisseur et ne lit pas le port de Gluetun :
ce numéro doit rester stable. Une modification de port ou de sous-réseau exige
le retrait explicite des anciennes règles avant reconfiguration.

Le DNS et les annonces HTTP(S), les pairs TCP/UDP, le DHT et les trackers UDP
peuvent emprunter cette interface : il ne s’agit pas d’un proxy SOCKS5.
Le port ne doit pas être publié sur l’interface publique/directe d’Hydranos.

## Validation

```sh
python3 -m unittest discover -s packaging/gluetun-gateway -p test_gateway.py -v
sudo python3 packaging/gluetun-gateway/test_netns.py
```

Le test privilégié utilise exclusivement des espaces réseau jetables. Il vérifie
une sortie directe et une sortie VPN distinctes, TCP/UDP, DNS, connexions
entrantes, l’idempotence, la perte de route VPN et la recréation de la passerelle.
Aucun conteneur Docker réel ni accès Internet n’est utilisé par ce test.

Avant une migration réelle, vérifier `/api/network/check`, l’adresse vue par les
trackers et le comportement pendant une panne. Le contrôleur ne migre aucun
torrent, ne modifie aucun fichier de données et n’arrête aucun client existant.
