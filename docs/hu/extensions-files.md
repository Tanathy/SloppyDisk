# Fájleszközök

[Tartalom](README.md) · [Bővítmények](extensions.md) · [Nézők](extensions-viewers.md) · [Fájlműveletek](files.md) · [In English](../en/extensions-files.md)

[Archívumok](#archívumok) · [Mappák szinkronizálása](#mappák-szinkronizálása) · [Fájlok összehasonlítása](#fájlok-összehasonlítása) · [Ellenőrzőösszegek](#ellenőrzőösszegek) · [Darabolás és összefűzés](#darabolás-és-összefűzés) · [HEX szerkesztő](#hex-szerkesztő) · [Képduplikátum-kereső](#képduplikátum-kereső)

Az archívumok kivételével mind az **Eszközök, Fájlok** alatt van.

## Archívumok

| | |
| --- | --- |
| Megnyitja és készíti | `zip` `7z` `tar` `tar.gz` `tar.bz2` `tar.xz` `tar.zst` `gz` `bz2` `xz` `zst` |
| Csak megnyitja | `jar`, és a kötetekre darabolt archívumot az első részéről, `.001` |

Az `Enter` mappaként nyitja meg az archívumot. Fájlt ki- és bemásolni, illetve törölni lehet benne; átnevezni és új mappát készíteni nem. A magában álló `gz`, `bz2`, `xz` és `zst` egyetlen fájlt tárol, és nem módosítható, ahogy a kötetekre darabolt sem.

Az `Alt+F5` a kijelölteket tömöríti a másik panelbe. Az ablak a formátumot, a szintet (0–9) és a jelszót kérdezi; jelszava a `zip` és a `7z` archívumnak lehet. A *Darabolás kötetekre* adott méretűre vágja az eredményt. A *Külön archívumok* ehelyett teljes `zip` fájlokat készít, mindegyik megnyílik a többi nélkül.

| | |
| --- | --- |
| `Alt+Shift+F5` | tömörít, aztán törli az eredetieket |
| `Alt+F9` | kicsomagol a másik panelbe |
| `Alt+Shift+F9` | tesztel |

A védett archívumba tett fájl megkapja annak jelszavát. Az elsőként felajánlott formátum a **Beállítások, Archívumok** lapon van.

## Mappák szinkronizálása

![Mappák szinkronizálása](../../screenshots/folder-sync.png)

A két panel mappájával indul. Az **Összehasonlítás** felsorolja az eltéréseket, az irányt nyíl mutatja; a nyílra kattintva változik, a kijelölt soroknál a `Ctrl+Left` és a `Ctrl+Right` állítja.

| | |
| --- | --- |
| Csak ezek | [maszkok](panels.md#maszkok) |
| Almappákkal | |
| Tartalom összehasonlítása | mindkét fájlt elolvassa, nem hisz a méretnek és a dátumnak |
| Dátum figyelmen kívül | csak a méret számít |
| A jobb a bal másolata lesz | ami a bal oldalról hiányzik, a jobbon törlődik |

A két másodpercen belüli dátum azonosnak számít, a FAT ennél pontosabban nem tárolja. A **Szinkronizálás** megmutatja, hány fájl merre megy és mennyi törlődik, és igenre vár. A munka a [várólistán](files.md#a-várólista) fut, a törölt fájlok a lomtárba kerülnek.

Egy mappapár a beállításaival együtt elmenthető. A *Fájlok összehasonlítása* egy sor két változatát nyitja meg egymás mellett.

## Fájlok összehasonlítása

![Fájlok összehasonlítása](../../screenshots/file-compare.png)

A két kijelölt fájlt veszi. Ha csak egy van, a párja a másik panel azonos nevű fájlja.

| | |
| --- | --- |
| `F7`, `F8` | előző, következő eltérés |
| `Alt+Left`, `Alt+Right` | arra az oldalra másolja a részt |
| `Enter`, `Insert`, `Delete` | sor szerkesztése, beszúrása, törlése |
| `Tab` | a másik oldal |
| `Ctrl+Z`, `Ctrl+Y`, `Ctrl+S` | visszavonás, újra, mentés |

A *Csak az eltérések*, a *Kis- és nagybetű mindegy* és a *Szóközök mindegy* azon változtat, ami látszik. A mentés megtartja a fájl kódolását és sorvégeit, és nem hajlandó rá, ha közben egy másik program módosította.

Szöveg 64 MB-ig. Minden mást *Bájtonként* vet össze, szerkesztés nélkül.

## Ellenőrzőösszegek

![Ellenőrzőösszegek](../../screenshots/checksums.png)

**Ellenőrzőösszeg készítése** a kijelölt fájlokhoz és mappákhoz: CRC-32 (`.sfv`), MD5, SHA-1, SHA-256, SHA-384 vagy SHA-512, egy fájlba vagy mindegyik mellé külön. Letöltés ellenőrzéséhez illeszd be a közzétett értéket az *Összevetés ezzel* mezőbe.

Az **Ellenőrzőösszeg ellenőrzése** egy ilyen fájlon végigmegy a listáján, és megmondja, mi egyezik, mi tér el, mi hiányzik. Az `.sfv` mellett a `sha256sum` és rokonai kimenetét, a BSD-s alakot és a `SHA256SUMS` nevű fájlokat is olvassa.

## Darabolás és összefűzés

![Fájl darabolása](../../screenshots/split.png)

`name.001`, `name.002` és így tovább, mellettük egy `name.crc` az eredeti névvel, mérettel és ellenőrzőösszeggel. A felajánlott méretek az 1,44 MB-os floppytól a DVD-ig mennek, bármi más beírható.

Az összefűzéshez bármelyik részre állhatsz. Ha van `.crc`, az eredményt ahhoz méri.

## HEX szerkesztő

![HEX szerkesztő](../../screenshots/hex.png)

`Ctrl+Shift+F3`, a harmadik oszlopban, 256 MB-ig.

A `Tab` a hex és a szöveges oldal között lép, az `Insert` a beszúrás és a felülírás között vált. A *Pozíció* egy helyre ugrik, a *Keresés* hex bájtokat vagy szöveget vár. `Ctrl+Z` és `Ctrl+Y`: visszavonás és újra, a `Ctrl+S` ment, a `Ctrl+Shift+S` más néven.

## Képduplikátum-kereső

![Képduplikátum-kereső](../../screenshots/duplicates.png)

Akkor is megtalálja egy kép másolatait, ha más a mérete, a minősége vagy a formátuma, vagy ha elforgatták, tükrözték. Ezeket olvassa: `jpg` `png` `gif` `bmp` `webp` `tif` `ico` `tga`.

A **Mappák** alatt van, hol keressen. Az *Itt minden marad* mappát összeveti a többivel, de benne semmit nem jelöl törlésre. A *Kivágások* nagyobb képek részleteit is keresi, ez tovább tart. Az *Ez maradjon meg* dönti el, mi marad egy csoportból: az adott mappában lévő, a legnagyobb felbontású, a legnagyobb vagy a legrégebbi, az általad megadott sorrendben.

| Egyezés | |
| --- | --- |
| Csak másolatok | ugyanaz a kép |
| Másolatok és közeli változatok | kisebb javítással is |
| Minden hasonló | ugyanannak a jelenetnek a felvételei; itt az eltérések be vannak keretezve |

Az **Eredmény** lapon két kép egymás mellett, elválasztó vonallal vagy nagyító alatt nézhető. A *Nem duplikátumok* a későbbi keresésekből is kihagyja a csoportot, amíg a *Mutasd újra* vissza nem hozza. A megjelöltek összegzés után a lomtárba vagy egy mappába kerülnek; a *Listázás a panelbe* a fájllistának adja át őket.

Az idő a képek számának négyzetével nő. Százezer kép hosszú keresés.
