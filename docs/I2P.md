# Moteurs I2P

Hydranos peut dédier un moteur Race ou Hoard à I2P. Le routeur I2P est externe : Hydranos se connecte à son pont SAM 3.1, sans installer ni configurer le routeur. Le support est expérimental tant que l'interopérabilité avec Java I2P et i2pd n'a pas été vérifiée sur un réseau réel.

## Création

Dans "Nœuds" > "Ajouter un moteur", choisir le rôle Race ou Hoard puis le réseau "I2P uniquement (SAM, expérimental)". Renseigner l'adresse IP et le port SAM, par exemple `127.0.0.1:7656`, puis redémarrer Hydranos. Le port du moteur reste un identifiant de configuration unique ; aucun port BitTorrent TCP/UDP n'est ouvert sur l'hôte pour ce moteur.

Le pont SAM doit être activé sur un routeur I2P existant et joignable depuis Hydranos. Dans un conteneur, `127.0.0.1` désigne le conteneur lui-même : utiliser l'adresse IP privée accessible du routeur si celui-ci est ailleurs. SAM n'est pas chiffré sur le réseau local et ne doit pas être publié sur Internet. Cette première version utilise SAM sans authentification ni TLS.

Exemple de configuration pour deux moteurs dédiés :

```toml
[[engine]]
name = "i2p-race"
role = "race"
[engine.session]
listen_port = 16473
i2p_sam = "127.0.0.1:7656"

[[engine]]
name = "i2p-hoard"
role = "hoard"
[engine.session]
listen_port = 16474
i2p_sam = "127.0.0.1:7656"
```

Sélectionner explicitement le moteur I2P lors de l'ajout d'un `.torrent` ou d'un magnet, ou lui affecter une catégorie. Sans sélection, les règles habituelles d'Hydranos restent applicables : le moteur par défaut ne devient pas I2P. Les magnets doivent fournir au moins un tracker I2P dans leurs paramètres `tr=`. Pour la graduation Race vers Hoard, choisir une catégorie de destination affectée au Hoard I2P. Les copies, déplacements locaux et graduations entre I2P et un moteur classique sont refusés.

## Réseau et isolation

Chaque moteur conserve une seule session SAM et une destination temporaire, partagées entre ses annonces et ses connexions entrantes/sortantes. Race I2P et Hoard I2P peuvent utiliser le même routeur tout en ayant des sessions distinctes. Limiter le nombre de moteurs I2P : chaque session consomme des tunnels sur le routeur.

- Les annonces HTTP/HTTPS visent exclusivement des hôtes `.i2p`, y compris `.b32.i2p`. Elles utilisent la destination publique complète du moteur dans `ip=`, pas l'adresse IP de l'hôte. Aucun DNS I2P n'est demandé au résolveur de l'hôte.
- Les réponses compactes contiennent des hashes de destination de 32 octets ; les réponses non compactes peuvent fournir une destination Base64 avec ou sans `.i2p`. Les ports de pairs sont ignorés, conformément au protocole I2P.
- DHT classique, PEX classique, découverte LAN, uTP, trackers UDP, webseeds, relais PROXY v2 et redirection de ports sont désactivés pour ces moteurs, même si leur profil Race/Hoard les active. Les réglages VPN/proxy hérités ne remplacent pas SAM.
- Les tests d'IP de sortie Internet sont ignorés pour ces moteurs. Le tableau des moteurs et la configuration indiquent SAM et l'état de sa session.
- Une erreur de démarrage laisse le moteur hors ligne. Une coupure de la session SAM ferme ses flux et bloque les nouvelles annonces/connexions. Redémarrer Hydranos une fois le routeur rétabli ; aucune reconnexion directe n'est tentée.

Un adaptateur SOCKS authentifié, limité à la boucle locale et aux destinations I2P, permet aux piles HTTP et BitTorrent existantes d'utiliser la même session SAM. Les adresses `fd…` employées en interne sont des identifiants de pairs, pas des adresses IPv6 à joindre. Les autres moteurs conservent leurs propres routes.

## Limites de cette première version

Pas de mode mixte I2P/Internet, de DHT I2P, de `i2p_pex`, de trackers UDP I2P ni de destination persistante entre redémarrages. Les liens sans tracker ne peuvent donc pas découvrir leurs pairs. MSE/RC4 et l'extension optionnelle BEP 6 "allowed fast" sont désactivés sur I2P ; le chiffrement du transport est fourni par I2P lui-même. Les noms de tracker sous forme de destination Base64 complète ne sont pas pris en charge ; employer leur nom `.i2p` ou `.b32.i2p`.

L'isolation décrite concerne le trafic BitTorrent des moteurs I2P. Les flux du démon (RSS, téléchargement d'un fichier `.torrent` depuis une URL, mises à jour, webhooks) continuent de suivre la configuration de sortie du démon. Un moteur I2P ne peut pas servir de sortie Internet au démon. Les transferts vers d'autres nœuds doivent être configurés avec un moteur I2P sur le nœud distant.

Tests locaux : pont SAM simulé, annonces, formats de pairs, transport bidirectionnel, réception, isolation entre sessions, refus des destinations classiques et coupure. Ils ne constituent pas une validation sur le réseau I2P public.

Références : [SAM v3](https://i2p.net/en/docs/api/samv3/) et [BitTorrent sur I2P](https://i2p.net/en/docs/applications/bittorrent/).
