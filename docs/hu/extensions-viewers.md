# Nézők

[Tartalom](README.md) · [Bővítmények](extensions.md) · [Fájleszközök](extensions-files.md) · [Panelek és nézetek](panels.md#gyorsnézet) · [In English](../en/extensions-viewers.md)

[Szövegnézegető](#szövegnézegető) · [Képnéző](#képnéző) · [3D modell néző](#3d-modell-néző) · [Médialejátszó](#médialejátszó) · [Mappaáttekintő](#mappaáttekintő) · [Fájl-metaadatok](#fájl-metaadatok)

A [gyorsnézetben](panels.md#gyorsnézet) működnek: `Ctrl+Q`, `Ctrl+Shift+Q`, vagy `F3`, ha a fájlhoz nincs program megadva.

## Szövegnézegető

![Forráskód](../../screenshots/code.png)

| | |
| --- | --- |
| Szöveg | UTF-8, UTF-16 és az egybájtos kódlapok, a tartalomból felismerve |
| Forráskód | nagyjából 46 nyelv és formátum színezve, a Rusttól és a Pythontól az inin, diffen és feliraton át a G-kódig |
| Markdown | oldalként, táblázatokkal, feladatlistákkal, lábjegyzetekkel és képekkel; a *Forrás* a nyers szöveget mutatja |
| Dokumentumok | `docx` `docm` `dotx` `dotm` `odt` `ott` `fodt` `rtf` `epub` `pdf` |

![Markdown](../../screenshots/markdown.png)

A beágyazott képek látszanak, a linkek kattinthatók, a szöveg kijelölhető és másolható. A keresőben az `Enter` a következő, a `Shift+Enter` az előző találatra lép.

A PDF-ből a szöveg látszik, a tördelés nem. A szkenneltben nincs szöveg, ezt a néző meg is írja. Jelszóval zárolt fájlt nem nyit meg.

8 MB fölött nincs színezés és sortörés, 64 MB-nál pedig levágja a szöveget.

Hogy mi tartozik ide, az egy lista: a **Beállítások, Szövegnézegető** lapon vannak a szöveg, a Markdown és a dokumentumok kiterjesztései. Oda írd fel a sajátjaidat.

## Képnéző

![Bélyegképek és egy kép](../../screenshots/pictures.png)

`png` `jpg` `gif` `bmp` `webp` `ico` `tga` `tif`, 512 MB-ig. A görgő ott nagyít, ahol a mutató áll, húzva a kép mozog, dupla kattintásra 100% és teljes kép között vált. A fotókat úgy forgatja, ahogy a fényképezőgép feljegyezte.

A panelek bélyegképei is innen jönnek.

Ha a képekhez program van megadva, az `F3` azt indítja. A *Képek megnyitása* a [beállításokban](settings.md#programok) fordít ezen.

## 3D modell néző

![3D modell](../../screenshots/model.png)

| | |
| --- | --- |
| Hálók | `stl` `obj` `ply` `off` `3mf` `amf` |
| Jelenetek | `gltf` `glb` `fbx` `dae` `usd` `usda` `usdc` `usdz` `wrl` `vrml` `x3d` `x3dv` |
| CAD | `step` `stp` `p21` `iges` `igs` `dxf` |

A bal gomb forgatja a modellt, a jobb vagy a középső mozgatja, a görgő nagyít, dupla kattintásra újra az egész látszik.

Nem olvassa a Draco és meshopt tömörítést a glTF-ben, a más fájlokra hivatkozó USD-jeleneteket, a VRML 1-et, a bináris DXF-et és az ACIS testeket. Ha egy fájlnak csak egy része maradt ki, az állapotsor megmondja, melyik.

## Médialejátszó

Videó: `mp4` `m4v` `mov` `mkv` `webm` `avi` `wmv` `asf` `mpg` `mpeg` `mpe` `ts` `m2ts` `mts` `vob` `3gp` `3g2` `flv` `ogv`. Hang: `mp3` `m4a` `m4b` `aac` `flac` `wav` `wma` `ogg` `oga` `opus` `aif` `aiff` `ac3` `ec3` `amr` `mka` `mp2` `ape` `wv`.

Windowson a rendszer kodekjeit használja. Ha azok nem boldogulnak, és van telepítve VLC, mpv, MPC-HC vagy MPC-BE, azzal játssza le a panelen belül. Linuxon a GStreamer dolgozik.

A megnyitott fájl az első képkockán áll. El is indulhat magától, hanggal vagy némán: **Beállítások, Médialejátszó**.

## Mappaáttekintő

![Mappaáttekintő](../images/folder-overview.png)

`Ctrl+Q` egy mappán: mi van benne és az almappáiban, fajták szerint. A gyűrűre kattintva darabszám és méret között vált. A hivatkozott mappákba nem megy be, szervereken és archívumokban nem működik.

## Fájl-metaadatok

![Oszlopok beállítása](../../screenshots/columns.png)

A fájlokban tárolt adatok a lista oszlopaiként: egy fotó gépe és expozíciója, előadó és album, egy videó hossza és kodekje, egy dokumentum szerzője, egy program aláírása, architektúrája és kért jogosultsága, hozzáférési jogok, a cím, ahonnan a fájl letöltődött.

Kattints jobb gombbal a fejlécre, **Oszlopok beállítása**, és keress rá arra, ami kell. A *Felderítés ebben a mappában* azokat a mezőket sorolja fel, amelyek az ottani fájlokban tényleg megvannak. Az oszlopok panelenként külön vannak, és a [mentett nézet](panels.md#nézetek) megőrzi őket.

A csak felhőben lévő fájlok ott maradnak, egy oszlop kedvéért semmi nem töltődik le.

Windowson a rendszer tulajdonságmezői is a listában vannak, a Windows nyelvén. Ezek és az aláírások Linuxon hiányoznak.
