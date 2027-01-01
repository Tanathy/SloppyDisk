# Lemezek

[Tartalom](README.md) · [Bővítmények](extensions.md) · [Hálózat](extensions-network.md) · [Hibaelhárítás](troubleshooting.md) · [In English](../en/extensions-disks.md)

[Helyreállítás](#helyreállítás) · [Lemezklónozás](#lemezklónozás)

Mindkettő az **Eszközök, Lemez** alatt van, saját ablakkal, és mindkettőhöz rendszergazdai jog kell (Linuxon root).

## Helyreállítás

![Keresés](../images/recovery-scan.png)

Törölt fájlok, elveszett partíciók, formázott meghajtók. A lemezt csak olvassa, és amit talál, nem menthető vissza ugyanarra. Ha fontos dolog törlődött, előbb hagyd abba annak a meghajtónak a használatát.

Válaszd ki felül a lemezt, vagy nyiss meg egy lemezképet: `vhd` `vhdx` `vmdk` `vdi` `e01` `img` `dd` `raw` `bin` `ima`.

| Mód | |
| --- | --- |
| Gyors keresés | a fájlrendszer bejegyzéseit olvassa: a törölt fájlok nevét és mappáit, rövid idő alatt |
| Mély keresés | a teljes területet is végigolvassa, és 178 fájlfajtát ismer fel a tartalmából; ezeknek nincs neve |

A *Szövegtöredékek* mezőbe olyan szöveget írj, amire emlékszel, több esetén `;` jellel elválasztva.

NTFS, FAT, exFAT, ext2/3/4, HFS+, APFS, XFS, Btrfs, squashfs és EROFS fájlrendszert olvas, LVM-en és a Windows dinamikus lemezein is. ReFS-t nem. A BitLockerrel vagy LUKS-szal titkosított kötetet előtte fel kell oldani.

![Eredmény](../images/recovery-results.png)

Az eredmény már keresés közben ott van, előnézettel. A *Törölt* általában épségben menthető, a *részben felülírva* sérült lesz, a *Felülírva* elveszett.

A **Partíciók** lap a lemez tábláját mutatja, és megkeresi az elveszetteket. A talált partíció ugyanúgy átvizsgálható, mint bármelyik másik, vagy megnyitható a panelen. Ha semmi nem került elő, de tudod, hol kezdődött, a *Kötet kézzel* a számokat várja. A partíciós táblába nem ír.

Hibásodó lemez: a lassú és olvashatatlan szakaszokat a végére hagyja, és a leállított keresés később folytatható. Amit beolvas, azt közben lemezképbe is írhatja, a további keresések pedig már azon futhatnak a lemez helyett. A **Felület** lap hibákat keresve végigolvassa a teljes lemezt, újra próbálja a rossz területeket, és exportálja a térképet a `ddrescue` számára.

Az SSD magától kiüríti a törölt blokkokat (TRIM), gyakran másodperceken belül. Azokból semmi nem hozható vissza.

## Lemezklónozás

![Elrendezés](../images/clone-layout.png)

Teljes lemez vagy egyetlen partíció, másik lemezre vagy `vhd`, `vhdx`, `vmdk` fájlba, és vissza.

| Lépés | |
| --- | --- |
| Forrás | lemez, partíció vagy virtuális lemez |
| Cél | minden törlődik róla |
| Elrendezés | mi másolódik, és kié a maradék hely |
| Összegzés | mi vész el; pipa után indul |

A *Foglalt területek* kihagyja az üres részt, a *Minden szektor* azt is másolja. *A cél visszaolvasása* a kész másolatot veti össze a forrással. Ha a forrás nagyobb a célnál, az NTFS, az ext4 és a Btrfs zsugorítható.

![Futás közben](../images/clone-running.png)

Bezárt ablakkal a háttérben megy tovább. A végén a gép elaludhat vagy kikapcsolhat, a jelentés elmenthető.

Az a lemez, amelyikről a rendszer fut, nem klónozható. Ahhoz másikról kell indítani a gépet. A leállított klónozás nem folytatható, elölről kell kezdeni. A különbségi lemezeket és a tömörített `vmdk` fájlokat nem támogatja.
