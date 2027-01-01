# Hálózat

[Tartalom](README.md) · [Bővítmények](extensions.md) · [Lemezek](extensions-disks.md) · [Beállítások](settings.md) · [In English](../en/extensions-network.md)

[Távoli kapcsolatok](#távoli-kapcsolatok) · [Hálózati környezet](#hálózati-környezet) · [Telefonok](#telefonok) · [Hálózati felderítés](#hálózati-felderítés) · [API-tesztelő](#api-tesztelő) · [Socketek](#socketek) · [WebSocket](#websocket)

## Távoli kapcsolatok

![Távoli kapcsolatok](../../screenshots/connections.png)

FTP, FTPS, SFTP, SCP, S3 és WebDAV. A mentett szerverek a meghajtók közti *Szerverek* gombról nyílnak, és mappaként működnek: másolás, átnevezés, `F3`, `F4`. Az `F4`-gyel szerkesztett fájl minden mentés után feltöltődik.

| | |
| --- | --- |
| `Ctrl+F` | a kapcsolatok listája |
| `Ctrl+N` | új kapcsolat |
| `Ctrl+Shift+F` | bontás |
| URL letöltése... | egy fájl a webről a panelbe |

A nevek és a jelszavak a [tárolóban](settings.md#a-bővítmények-titkainak-tárolója) vannak.

| | Alapérték | |
| --- | --- | --- |
| Időtúllépés | 15 mp | |
| Életben tartás | 30 mp | |
| Kísérletek | 2 | köztük 5 mp |
| Várakozás kapcsolatok között | 1 mp | olyan szerverekhez, amelyek kitiltják a türelmetlent |
| Tétlenségi bontás | 10 perc | |
| Passzív mód | be | FTP |
| Ügynök kulcsai, Keyboard-interactive | be | SSH; a jelszó vagy a privát kulcs fájl mellett |
| SCP, ha nincs SFTP | be | SSH |

A megszakadt kapcsolatot magától újraépíti, FTP-n és SFTP-n az átvitel onnan folytatódik, ahol abbamaradt. Egy szerveren legfeljebb négy átvitel fut egyszerre.

Az SSH-szerver kulcsát az első kapcsolódáskor megjegyzi. Ha később megváltozik, addig nem kapcsolódik, amíg meg nem nyomod a **Kulcs elfelejtése** gombot.

Az `Alt+Enter` SSH-n a tulajdonost, a csoportot és a jogokat mutatja, és módosítja is. Az S3 nem tud mappát átnevezni.

## Hálózati környezet

A *Hálózat* gomb a meghajtók között: hálózati meghajtók, hálózati helyek, gépek és megosztásaik. Linuxon a GVfs szolgálja ki, a jelszó a kulcstartóban hagyható.

## Telefonok

Az MTP-s telefonok, fényképezőgépek és lejátszók saját gombot kapnak, amíg csatlakoztatva vannak. A telefont fel kell oldani, és fájlátvitelre állítani. Némelyik eszköz nem enged mozgatni a saját mappái között, ott csak a másolás megy.

## Hálózati felderítés

![A hálózat térképe](../images/network-map.png)

A **Felderítés** megkeresi a helyi hálózat eszközeit: név, cím, gyártó, miféle eszköz, nyitott szolgáltatások, a weboldala címe. Listában vagy térképen. Rendszergazdai jog nem kell hozzá. Csak IPv4, legfeljebb 1022 cím, a portok közül 27-et próbál.

A kiválasztott eszköznek gombja van a weboldalához és a megosztásaihoz. Ami megvolt, de már nem válaszol, az időponttal a listában marad.

A **Ping** megadott számú alkalommal vagy leállításig fut. A **Lekérdezés** nevet, IP- vagy MAC-címet vár: DNS-rekordok, fordított név, gyártó.

## API-tesztelő

![API-tesztelő](../../screenshots/api-tester.png)

HTTP-kérések a harmadik oszlopban, gyűjteményekkel, környezetekkel, előzményekkel és sütikkel.

| | |
| --- | --- |
| Törzs | form-data, urlencoded, raw, bináris, GraphQL |
| Hitelesítés | Basic, Bearer, API key, Digest, OAuth 1.0 és 2.0, AWS Signature, Hawk, JWT; a mappa továbbadja annak, ami benne van |
| Változók | `{{name}}` bárhol, a környezetből, a gyűjteményből vagy a globálisakból; a `{{$guid}}` és társai generáltak |
| Ellenőrzések | állapotkód, idő, fejlécek, érték a válaszból; az érték változóba is mehet |
| Futtató | egy teljes gyűjtemény, ismételve, CSV vagy JSON fájl soraival |
| Kód | a kérés cURL, `fetch`, Python, PowerShell, Go, wget alakban |

A Postman gyűjteményei (v2.1) importálhatók és exportálhatók. A bennük lévő szkriptek nem futnak, a leírásba kerülnek. NTLM és gRPC nincs.

A munkaterület a [tárolóban](settings.md#a-bővítmények-titkainak-tárolója) van, az előzmények az utolsó 200 kérést őrzik.

## Socketek

![MQTT](../images/sockets.png)

TCP kliens és szerver, UDP, MQTT 3.1.1, és DNS-lekérdezés egy választott szervertől. TLS a TCP és az MQTT kliensnél van. Az adat szövegként megy, vezérlőjelekkel (`\r\n`, `\x01`), vagy hex bájtokként, és minden küldött és fogadott adat a naplóba kerül.

A TCP szerver tesztelésre való: aki eléri a portot, az kapcsolódhat.

## WebSocket

![WebSocket](../images/websocket.png)

`ws` és `wss` kliens alprotokollokkal és saját fejlécekkel, Socket.IO v4, és egy szerver, amelyik vissza is tudja küldeni, amit kap. A szerver a `127.0.0.1` címen figyel, hacsak mást nem adsz meg.
