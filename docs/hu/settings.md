# Beállítások

[Tartalom](README.md) · [Gyorsbillentyűk](shortcuts.md) · [Bővítmények](extensions.md) · [Hibaelhárítás](troubleshooting.md) · [In English](../en/settings.md)

[Általános](#általános) · [Megjelenés](#megjelenés) · [Betűtípusok](#betűtípusok) · [Programok](#programok) · [IO műveletek](#io-műveletek) · [Gyorsbillentyűk](#gyorsbillentyűk) · [Bővítmények](#bővítmények) · [Szűrés és szabályok](#szűrés-és-szabályok) · [Névjegy](#névjegy)

`F9`, vagy **Eszközök, Beállítások**. Minden változtatás azonnal él, menteni nem kell. Amelyik bővítménynek saját beállítása van, annak a Névjegy alatt van lapja.

## Általános

![Általános](../../screenshots/preferences-general.png)

| | Alapérték | |
| --- | --- | --- |
| Nyelv | a rendszeré | 24 közül |
| Törlés megerősítése | be | |
| F8 / Delete a lomtárba helyez | be | kikapcsolva az `F8` végleg töröl, és a `Shift+F8` használja a lomtárat |
| Kijelölés a bal egérgombbal | ki | bekapcsolva a húzás keretet rajzol, a jobb gomb a menüt nyitja |
| A szóköz a következő sorra lép | be | |

### A bővítmények titkainak tárolója

A jelszavak, a kulcsok és az API-tesztelő teljes munkaterülete egy titkosított fájlban van: `data/config/secrets.vault`.

| Titkosítás | |
| --- | --- |
| Windows-fiók | Windowson ez az alap; csak ugyanannak a felhasználónak nyílik, ugyanazon a gépen |
| Mesterjelszó | futásonként egyszer kéri, bármelyik gépen jó; Linuxon csak ez van |

Az elfelejtett mesterjelszó nem pótolható, a tartalom vele vész.

## Megjelenés

| | Alapérték | |
| --- | --- | --- |
| Gombsor ikonmérete | 32 px | 16, 24 vagy 32 |
| Gombsor, ha nem fér ki | egy sor, görgethető | vagy legfeljebb két sor |
| Feliratok az ikonok alatt | be | |
| Stílus | Dark | vagy Light |
| Rejtett fájlok mutatása | ki | `Ctrl+H` is |
| Mappák elöl | be | |
| Színek fájltípus szerint | ki | [a lista](panels.md#színek-fájltípus-szerint) |

## Betűtípusok

| | Alapérték | |
| --- | --- | --- |
| Alkalmazás betűtípusa | beépített | bármelyik telepített, vagy egy `.ttf` a program mappájából |
| Terminál betűtípus | a rendszeré | fix szélességűt érdemes választani |
| Terminál betűméret | 14 | 8 és 32 között |

## Programok

Amit az `F3` és az `F4` indít. A *Programok felderítése* 45 ismert ingyenes nézőt, lejátszót és szerkesztőt keres, és felajánlja, amit talált.

| | Alapérték | |
| --- | --- | --- |
| Képek megnyitása | külső néző | vagy a beépített; választani csak bekapcsolt [Képnézővel](extensions-viewers.md#képnéző) lehet |
| Képnéző (F3) | Windowson az IrfanView | |
| Videólejátszó (F3) | az alapértelmezett program | |
| Egyéb fájlok (F3) | üres | a szöveg ilyenkor a [Szövegnézegetőben](extensions-viewers.md#szövegnézegető) nyílik |
| Szerkesztő (F4) | Windowson a Jegyzettömb | |
| Futtatás a beépített terminálban | ki | Vimhez, Neovimhez, nanóhoz |
| Beágyazás a harmadik oszlopba | ki | csak klasszikus Windows-programok, a Store-ból valók nem |

Az argumentumokban `%F` a fájl, `%N` a neve, `%P` a mappa, `%T` a másik panel mappája, `%S` a kijelölt fájlok.

## IO műveletek

![IO műveletek](../../screenshots/preferences-io.png)

A **Meghajtók** mindegyik mért sebességét mutatja. A *Teszt* ideiglenes fájlokat ír és olvas, legfeljebb 4 GB-ot és irányonként három másodpercig. A várólista ezekkel a számokkal dolgozik, és másolás közben pontosítja őket.

| | Alapérték | |
| --- | --- | --- |
| Sebességkorlát | nincs | műveletenként; a várólistán is átállítható |
| Ellenőrzés | ki | lásd [Másolás](files.md#másolás-és-mozgatás) |
| Ellenőrzés legfeljebb ekkora fájlig | minden fájl | |

### Smart Cache

| | Alapérték | |
| --- | --- | --- |
| Memória lassú meghajtókhoz | 4 GB | a szabad memória felénél sosem több |
| Fájlméret legfeljebb | 16 MB | a nagyobbat közvetlenül másolja |
| Lassú meghajtó | típus alapján | vagy mért sebesség alapján |

## Gyorsbillentyűk

Kattints egy billentyűre, és nyomd le az újat. Attól a parancstól, amelyiké volt, elveszi. A `×` billentyű nélkül hagyja a parancsot. A kereső névre és billentyűre is keres. Az összes [külön lapon](shortcuts.md) van.

## Bővítmények

![Bővítmények](../../screenshots/preferences-extensions.png)

Ki- és bekapcsolás, a hiányzók letöltése. Lásd [Bővítmények](extensions.md).

## Szűrés és szabályok

A szabálykészlet mondja meg, mi legyen a már meglévő fájlokkal, és mi az, amit soha nem kell másolni. A másolás ablaka megjegyzi a legutóbb használtat.

A rács az új fájlt veti össze a meglévővel: újabb, régebbi vagy azonos dátum, illetve nagyobb, kisebb vagy azonos méret. A kilenc mező mindegyike lehet *Rákérdezés*, *Felülírás*, *Kihagyás* vagy *Átnevezés*; kezdetben mind kérdez. Azonos dátumnál és méretnél a tartalmat hasonlítja össze, és az egyező fájlt kihagyja.

| | |
| --- | --- |
| Összevetett dátum | módosítás, létrehozás vagy utolsó hozzáférés |
| Kiterjesztésenként | saját rács egy maszkhoz, `*.log *.tmp` |
| Tiltólista | amit nem másol; a `\` végű mappákra vonatkozik, `node_modules\` |
| Üres helyőrző a célon | a kihagyott fájl létrejön ott, tartalom nélkül |

## Névjegy

Verzió, licencek, és az **Automatikus frissítés**: hetente, 2 hetente, havonta vagy soha. A rendszer csomagjaként telepített változatban ez a sor nincs meg.
