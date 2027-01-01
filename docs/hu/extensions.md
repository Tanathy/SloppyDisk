# Bővítmények

[Tartalom](README.md) · [Nézők](extensions-viewers.md) · [Fájleszközök](extensions-files.md) · [Hálózat](extensions-network.md) · [Lemezek](extensions-disks.md) · [In English](../en/extensions.md)

[Mind](#mind) · [Bekapcsolás](#bekapcsolás) · [Saját bővítmény](#saját-bővítmény)

## Mind

Az *Induláskor* oszlop azt a tízet jelöli, amelyiket az első indítás letölti.

| | Induláskor | Hol |
| --- | --- | --- |
| [Archívumok](extensions-files.md#archívumok) | igen | `Alt+F5`, `Alt+F9`, `Enter` egy archívumon |
| [Fájlok összehasonlítása](extensions-files.md#fájlok-összehasonlítása) | igen | Eszközök, Fájlok |
| [Mappák szinkronizálása](extensions-files.md#mappák-szinkronizálása) | igen | Eszközök, Fájlok |
| [Ellenőrzőösszegek](extensions-files.md#ellenőrzőösszegek) | igen | Eszközök, Fájlok |
| [Darabolás és összefűzés](extensions-files.md#darabolás-és-összefűzés) | igen | Eszközök, Fájlok |
| [HEX szerkesztő](extensions-files.md#hex-szerkesztő) | | Eszközök, Fájlok, vagy `Ctrl+Shift+F3` |
| [Képduplikátum-kereső](extensions-files.md#képduplikátum-kereső) | | Eszközök, Fájlok; a mappák helyi menüje |
| [Szövegnézegető](extensions-viewers.md#szövegnézegető) | igen | `F3`, `Ctrl+Q` |
| [Képnéző](extensions-viewers.md#képnéző) | | `F3`, `Ctrl+Q`, bélyegképek |
| [3D modell néző](extensions-viewers.md#3d-modell-néző) | | `F3`, `Ctrl+Q`, bélyegképek |
| [Médialejátszó](extensions-viewers.md#médialejátszó) | | `F3`, `Ctrl+Q` |
| [Mappaáttekintő](extensions-viewers.md#mappaáttekintő) | | `Ctrl+Q` egy mappán |
| [Fájl-metaadatok](extensions-viewers.md#fájl-metaadatok) | igen | jobb kattintás a panel fejlécére |
| [Távoli kapcsolatok](extensions-network.md#távoli-kapcsolatok) | igen | *Szerverek* a meghajtók között, `Ctrl+F` |
| [Hálózat](extensions-network.md#hálózati-környezet) | igen | *Hálózat* a meghajtók között |
| [Telefonok (MTP)](extensions-network.md#telefonok) | igen | eszközönként egy gomb a meghajtók között |
| [Hálózati felderítés](extensions-network.md#hálózati-felderítés) | | Eszközök, Hálózat |
| [API-tesztelő](extensions-network.md#api-tesztelő) | | Eszközök, Hálózat |
| [Socketek](extensions-network.md#socketek) | | Eszközök, Hálózat |
| [WebSocket](extensions-network.md#websocket) | | Eszközök, Hálózat |
| [Helyreállítás](extensions-disks.md#helyreállítás) | | Eszközök, Lemez; a meghajtók helyi menüje |
| [Lemezklónozás](extensions-disks.md#lemezklónozás) | | Eszközök, Lemez |

Ami ki van kapcsolva, abból se menüpont, se gomb, se billentyű nem marad.

## Bekapcsolás

![Bővítmények](../../screenshots/preferences-extensions.png)

**Beállítások, Bővítmények**. A pipa letölti a bővítményt, ha még nincs meg, és az rögtön működik. Az *Ellenőrzés* összeveti őket a közzétettekkel, és pótolja, ami hiányzik vagy sérült. Az Archívumoknak, a Médialejátszónak és a Szövegnézegetőnek saját lapja is van ugyanebben az ablakban.

A `.deb` csomaggal mind a 22 eleve a lemezen van.

## Saját bővítmény

Minden mappa bővítmény a `data/extensions` alatt, amelyikben van `extension.ini`. Ez itt egy parancsot tesz az Eszközök menübe, és megmutatja, amit a program kiír:

```ini
name = Git log
group = files
type = tool
command = git -C %P log --oneline -50
label = Git log
key = Ctrl+Shift+G
output = pane
```

| Típus | |
| --- | --- |
| `tool` | lefuttatja a `command` sort; `output = pane` mellett a harmadik oszlopban |
| `source` | egy program által adott mappa: a `list` soronként egy elemet ír ki, tabokkal elválasztva: név, `d` a mappa vagy `f` a fájl, megjegyzés |
| `column` | a lista egy oszlopa: a `command` minden fájlhoz a nevét, egy tabot és az értéket írja ki |
| `preview` | gyorsnézet a `formats` maszkjaihoz |
| `native` | Rust könyvtár az [`sc_api`](../../source/crates/sc_api/src/lib.rs) felületére; a programmal együtt kell fordítani |

`%F` a fájl, `%N` a neve, `%P` a mappa, `%T` a másik panel mappája, `%S` a kijelölt fájlok. Az [extensions](../../extensions) mappában mind natív.
