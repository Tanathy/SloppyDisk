# Fájlműveletek

[Tartalom](README.md) · [Panelek és nézetek](panels.md) · [Beállítások](settings.md) · [In English](../en/files.md)

[Másolás és mozgatás](#másolás-és-mozgatás) · [A várólista](#a-várólista) · [Már meglévő fájlok](#már-meglévő-fájlok) · [Törlés](#törlés) · [Átnevezés](#átnevezés) · [Csoportos átnevezés](#csoportos-átnevezés) · [Attribútumok, megjegyzések, parancsikonok](#attribútumok) · [Fájlkeresés](#fájlkeresés) · [A panelek összevetése](#a-panelek-összevetése)

## Másolás és mozgatás

Az `F5` másol, az `F6` mozgat, a másik panel mappájába. Húzással is megy, `Shift` mellett mozgat. Jelölés nélkül a kurzor alatti elem megy.

| Az ablakban | |
| --- | --- |
| Hova | átírható; a `D:\Backup\*.bak`, vagy egyetlen elemnél egy új név, menet közben átnevez |
| Csak ezek | maszkok, mappákhoz |
| Szabálykészlet | mi legyen a [meglévő fájlokkal](#már-meglévő-fájlok), és mi maradjon ki |
| Ellenőrzés | *Ki*, *Normál*: visszaolvassa a másolatot, *Szigorú*: előbb ki is írja a lemezre |
| Szimbolikus linkek követése | azt másolja, amire a link mutat |
| Jogosultságok másolása | a jogokat is |

A fájlok ideiglenes néven íródnak, és csak a végén kapják meg a sajátjukat, így egy félbeszakadt másolat sosem látszik késznek. Amit nem sikerült átmásolni, az kijelölve marad, a végén pedig lista mondja meg az okát, *Sikertelenek újra* gombbal. Ha megtelt a cél, a művelet helyre vár.

Azonos köteten belül a mozgatás átnevezés. Máskor minden forrásfájl csak a saját másolata után törlődik.

A `Shift+F5` ugyanabban a mappában kettőz meg, a `Shift+F7` a másik panelen készít mappát, a `Ctrl+C`, `Ctrl+X` és `Ctrl+V` más programokkal is működik.

## A várólista

![Fájlműveletek](../../screenshots/queue-dark.png)

Minden a háttérben fut. A gombsor csempéje mutatja a haladást, kattintásra megnyílik az ablak.

A külön meghajtókon dolgozó műveletek egyszerre futnak. Ugyanazon a meghajtón sorba állnak: egy merevlemez, pendrive vagy hálózati megosztás egyet visel el egyszerre, egy SSD annyit, amennyi még nem lassítja egymást. Ezt a program mérésből tanulja meg. A szám az ablakban kézzel is megadható, *Auto* mellett rá van bízva.

Minden sor szüneteltethető, indítható, eltávolítható, és kaphat sebességkorlátot. Kinyitva a fájljai és a szabályai látszanak.

Ha egy lassú meghajtóról több másolás indul, minden fájlt egyszer olvas be, és a memóriából írja az összes célra, lásd [Smart Cache](settings.md#smart-cache).

Ha kilépéskor van befejezetlen művelet, előbb rákérdez.

## Már meglévő fájlok

Amíg ezek várnak, a többi halad tovább. A várólista sora kinyílik, benne a listával: *Csere*, *Régebbi cseréje*, *Kihagyás* vagy *Mindkettő marad, számozva*, egyre vagy mindre. Az **Alkalmaz** gombig semmi nem történik. A *későbbiekre is* a még hátralévő fájlokra is válaszol.

Ha kevesebb kérdést akarsz, készíts [szabálykészletet](settings.md#szűrés-és-szabályok).

## Törlés

Az `F8` vagy a `Delete` a lomtárba tesz, `Shift` mellett véglegesen töröl. A kettő a beállításokban megcserélhető.

A használatban lévő fájlok ott maradnak, a többi törlődik. A lista megmutatja, melyik program fogja őket, a *Program bezárása* pedig udvariasan kilépésre kéri. Szolgáltatást és rendszerfolyamatot innen nem lehet bezárni.

## Átnevezés

A `Shift+F6` a kurzor alatti elemet nevezi át, a `Shift+F4` szövegfájlt készít, és megnyitja a szerkesztőben.

## Csoportos átnevezés

![Csoportos átnevezés](../../screenshots/multi-rename.png)

`Ctrl+M`, a kijelölt fájlokra vagy egy keresés találataira. Az új nevek már azelőtt ott vannak a listában, hogy bármi történne.

| A maszkokban | |
| --- | --- |
| `[N]` `[E]` | név, kiterjesztés |
| `[N1-3]` `[N3-]` `[N2]` | egy része, betű szerint |
| `[C]` | számláló; a kezdete, a lépése és a jegyek száma mellette van |
| `[P]` | a mappa neve |
| `[YMD]` `[hms]` | a fájl dátuma és ideje |
| `\` | mappát készít: `[YMD]\[N]` |

Egyszerre több csere is mehet: a *Keresés* mezőbe `ä|ö`, a *Csere erre* mezőbe `ae|oe`. Ha a *Reguláris kifejezés* be van kapcsolva, a `|` a szokásos jelentését kapja.

A *Szövegként* gomb szerkeszthető szöveggé alakítja a neveket, soronként egyet. A *Nevek betöltése* fájlból veszi őket, a lista sorrendjében.

A **Visszavonás** a legutóbbi futást csinálja vissza, amíg az ablak nyitva van. A maszkok néven elmenthetők.

## Attribútumok

**Fájl, Attribútumok és dátum**: mindegyik lehet be, ki vagy változatlan, a mappák teljes tartalmára is. Linuxon ezek az olvasás, írás és futtatás bitjei.

### Megjegyzések

A `Ctrl+Z` a kurzor alatti fájlhoz ír megjegyzést. A mappa `descript.ion` fájljában vannak, és a fájllal tartanak, ha itt másolod, mozgatod vagy nevezed át.

### Parancsikonok

A `Ctrl+Shift+F5` parancsikont tesz a másik panelbe: Windowson `.lnk` fájlt, Linuxon szimbolikus linket.

## Fájlkeresés

![Fájlkeresés](../../screenshots/find.png)

`Alt+F7`. Név [maszkkal](panels.md#maszkok), almappákkal vagy nélkülük, szöveg vagy hex bájtok a fájlban, egész szavak, reguláris kifejezés, UTF-16.

A **Speciális** lapon dátum, méret, attribútumok és duplikátumok vannak: azonos név, méret vagy tartalom, tetszőlegesen kombinálva. A *Keresés archívumokban* azokba néz bele, amelyeket az [Archívumok](extensions-files.md#archívumok) bővítmény megnyit.

A *Listába* a panelbe teszi az eredményt, ahol úgy jelölhető, másolható, nevezhető át, mint egy mappa tartalma. A *Keresés a találatokban* tovább szűkíti. A keresések elmenthetők.

## A panelek összevetése

A `Shift+F2` mindkét panelen megjelöli, ami ott újabb, vagy a másikból hiányzik. A *Panelek összevetése, az azonosak elrejtése* csak az eltéréseket hagyja a listákban. A mappák belsejét nem nézi, arra a [Mappák szinkronizálása](extensions-files.md#mappák-szinkronizálása) való.

A `Ctrl+L` a kijelöltek helyfoglalását számolja össze, az `Alt+Shift+Enter` a lista összes mappájának méretét.
