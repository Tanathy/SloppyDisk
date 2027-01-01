# Panelek és nézetek

[Tartalom](README.md) · [Fájlműveletek](files.md) · [Gyorsbillentyűk](shortcuts.md) · [In English](../en/panels.md)

[Az ablak](#az-ablak) · [Közlekedés](#közlekedés) · [Fülek](#fülek) · [Jelölés](#jelölés) · [Parancssor](#parancssor) · [Gyorskeresés és szűrő](#gyorskeresés-és-szűrő) · [Nézetek](#nézetek) · [Oszlopok](#oszlopok) · [Gyorsnézet](#gyorsnézet) · [Terminál és harmadik oszlop](#terminál-és-harmadik-oszlop) · [Gombsorok](#gombsorok)

## Az ablak

![Két panel](../../screenshots/files.png)

Két panel, az egyik aktív. A műveletek az aktívból a másikba mennek. A `Tab` vált köztük.

A panelek közti vonal húzható, dupla kattintásra középre áll. Ha egy másik program változtat valamit a mappában, a lista magától frissül.

| Menü | |
| --- | --- |
| Fájl | ami a fájlokkal történik: megnyitás, nézet, másolás, átnevezés, törlés, tömörítés, attribútumok |
| Szerkesztés | a vágólap, és a kijelölt fájlok neve, útvonala vagy adatai szövegként |
| Jelölés | kijelölés, a két panel összevetése, méretek számítása |
| Ugrás | mappák, előzmények, meghajtók, fülek |
| Nézetek | a lista kinézete, rendezés, szűrők, gyorsnézet, mappafák, mentett nézetek |
| Eszközök | keresés, terminál, a bővítmények ablakai, Beállítások |
| Súgó | frissítés, Névjegy |

## Közlekedés

| | |
| --- | --- |
| Meghajtógombok | a panelek fölött; jobb kattintásra a meghajtó menüje jön |
| Útvonal | egy részére kattintva oda lép, dupla kattintásra átírható |
| `Ctrl+G` | bármilyen útvonal begépelve, archívum vagy fájl is |
| `Ctrl+D` | kedvenc mappák névvel, saját sorrendben, almenükben; a *Lista szerkesztése* is itt van |
| `Alt+Left`, `Alt+Right`, `Alt+Down` | vissza, előre, a bejárt mappák listája |
| `Alt+F10` | könyvtárfa ablakban |
| `Ctrl+Left`, `Ctrl+Right` | a kurzor alatti mappa a bal vagy a jobb panelen |
| `Ctrl+\` | a gyökér |
| `Ctrl+B` | ág nézet: az almappák minden fájlja egy listában |

Az a meghajtó, amelyik 15 másodpercig nem válaszol, halványsárga lesz. Közben máshol dolgozhatsz tovább.

A mappák, a fülek és az előzmények a következő indításkor is megvannak.

## Fülek

A `Ctrl+T` nyit, a `Ctrl+W` bezár, a sorrendjük húzással változtatható. A többi a jobb kattintás menüjében van: megkettőzés, átnevezés, másolás a másik panelbe, az ismétlődők bezárása, egy bezárt fül újranyitása.

A *Fül zárolása* a mappáján tartja a fület. A *Fül zárolása, mappaváltás engedélyezve* mellett járkálhatsz is benne.

## Jelölés

| | |
| --- | --- |
| Jobb kattintás | jelöl; lenyomva végighúzva többet |
| `Insert` | jelöl és továbblép |
| `Space` | ugyanaz, és kiszámolja a mappa méretét |
| `Shift` a nyilakkal, `PageUp`, `Home` és társaik | egy szakasz |
| `Ctrl` és kattintás, `Shift` és kattintás | egy elem, egy szakasz |
| `Num +`, `Num -` | jelölés és visszavonás maszkkal, `Shift` mellett csak a fájlokra |
| `Alt+Num +`, `Alt+Num -` | minden azonos kiterjesztésű |
| `Num *` | megfordítás |
| `Num /` | a legutóbbi művelet előtti jelölés |

Ha a bal gombhoz szoktál, a *Kijelölés a bal egérgombbal* a [beállításokban](settings.md#általános) van.

A helyi menühöz tartsd lenyomva a jobb gombot fél másodpercig, vagy nyomj `Shift+F10`-et. Windowson ez az Intéző menüje, a tetején a bővítmények pontjaival. Linuxon csak a bővítményeké.

A **Jelölés, Kijelölés mentése fájlba** a teljes útvonalakat írja ki soronként. A *Kijelölés betöltése fájlból* újra megjelöli őket.

### Maszkok

`*` és `?` a szokásos módon, több is lehet szóközzel elválasztva. Ami a `|` után áll, az kimarad: `*.jpg *.png|thumb*`. A `<` jellel kezdődő maszk reguláris kifejezés.

## Parancssor

A panelen begépelt betűk az alsó sorba mennek. Az `Enter` az aktuális mappában futtatja, `Shift+Enter` után a konzol nyitva marad. A `cd` a panelt viszi át.

A `Ctrl+Enter` a kurzor alatti nevet teszi a sorba, a `Ctrl+Shift+Enter` a teljes útvonalat, a `Ctrl+P` a mappát. A `Ctrl+E` az előző parancsot hozza vissza, az `Alt+F8` az utolsó 50-et.

## Gyorskeresés és szűrő

`Ctrl+Alt` (vagy `AltGr`) és betűk: az első olyan névre ugrik, amelyik így kezdődik.

A `Ctrl+S` gépelés közben szűri a listát, maszkkal is. Az `Esc` véget vet neki, a `Ctrl+Shift+S` a legutóbbit hozza vissza.

A **Nézetek, Szűrés** alatt tartós szűrők vannak: csak programok, egy maszk, csak a kijelöltek.

## Nézetek

![Egymás alatti panelek, mappafa és oldalsó gombsor](../../screenshots/layout.png)

| | |
| --- | --- |
| Teljes, Rövid, Bélyegképek | `Ctrl+F2`, `Ctrl+F1`, `Ctrl+Shift+F1` |
| Megjegyzés oszlop | `Ctrl+Shift+F2`, lásd [megjegyzések](files.md#megjegyzések) |
| Mappafa | `Ctrl+F8`: az aktív panel fává alakul |
| Külön mappafa | `Ctrl+Shift+F8`: egy a panelek mellett, mindkettőhöz egy, egy sem |
| Panelek egymás alatt | egymás mellett helyett |
| Oldalsó gombsor | egy második gombsor a bal szélen |

A *Mentés nézetként* nevet ad annak, amit látsz: lista, oszlopok, rendezés, mappafák, a panelek helyzete és az oldalsó gombsor. A mentett nézetek ugyanennek a menünek az alján vannak, és az aktív panelre hatnak.

A bélyegképeket a néző bővítmények adják. Nélkülük minden fájl az ikonját kapja.

### Színek fájltípus szerint

A nevek a típusuk szerint színt kaphatnak: programok, archívumok, képek és a többi. Alapból ki van kapcsolva, a kapcsoló és a lista a **Beállítások, Megjelenés** lapon van. A nevet, a maszkokat és a színt is te adod meg, az első illő sor győz. A `\` vagy `/` végű maszk mappákra vonatkozik.

![Színek](../images/file-colours.png)

## Oszlopok

![Oszlopok beállítása](../../screenshots/columns.png)

A fejlécre jobb gombbal kattintva jön a menü. Az **Oszlopok beállítása** ablakban a beépítettek (Kit., Méret, Módosítás, Attr) mindkét panelre kikapcsolhatók. A [Fájl-metaadatok](extensions-viewers.md#fájl-metaadatok) bővítménnyel sok további oszlop is van, panelenként külön, és a lista ezek szerint is rendezhető.

A szélesség húzással állítható, dupla kattintásra visszaáll.

## Gyorsnézet

A `Ctrl+Q` a másik panel helyén mutatja a kurzor alatti fájlt, a `Ctrl+Shift+Q` külön ablakban. Hogy mit tud megmutatni, az a bekapcsolt [nézőktől](extensions-viewers.md) függ. Archívumban is működik, fájlonként 512 MB-ig.

Az `F3` ugyanezt teszi, ha az adott fajtához nincs program megadva, lásd [Programok](settings.md#programok). Amit egyik néző sem ismer, azt a rendszer alapértelmezett programja nyitja meg.

## Terminál és harmadik oszlop

![Terminál](../../screenshots/terminal.png)

Az **Eszközök, Terminál** egy harmadik oszlopban nyit konzolt az aktív panel mappájában. A HEX szerkesztő, a szerverek listája, az API-tesztelő és még néhány bővítmény is itt lakik, mind külön fülön.

A kijelölt szöveget a `Ctrl+Shift+C` vagy a jobb kattintás másolja.

## Gombsorok

Kattints jobb gombbal a menü bármelyik parancsára, és válaszd a *Rögzítés a gombsorra* vagy a *Kitűzés az oldalsó sávra* pontot. Mappát és programot rá is húzhatsz a sávra. A gombok húzással rendezhetők.

A gomb jobb kattintásos menüjében vannak a tulajdonságai: parancs vagy program, argumentumok, indítási mappa, felirat, ikon, ablakméret, rendszergazdai jog.

| Az argumentumokban | |
| --- | --- |
| `%P` | aktuális mappa |
| `%T` | a másik panel mappája |
| `%N` | a kurzor alatti név |
| `%S` | a kijelölt fájlok |
