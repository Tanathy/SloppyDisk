# Telepítés

[Tartalom](README.md) · [Panelek és nézetek](panels.md) · [Beállítások](settings.md) · [In English](../en/install.md)

[Windows](#windows) · [Linux](#linux) · [Az adatmappa](#az-adatmappa) · [Frissítés](#frissítés) · [Eltávolítás](#eltávolítás)

## Windows

64 bites Windows 10 vagy 11. A [zipben](../../releases/win-x64/sloppydisk-win-x64.zip) egyetlen exe van. Olyan mappába tedd, amelybe írhatsz, tehát ne a Program Filesba.

Az első indításkor maga mellé tölti a nyelveket, a stílusokat és tíz bővítményt: Archívumok, Ellenőrzőösszegek, Fájlok összehasonlítása, Fájl-metaadatok, Mappák szinkronizálása, Hálózat, Telefonok, Távoli kapcsolatok, Darabolás és összefűzés, Szövegnézegető. A másik tizenkettő a **Beállítások, Bővítmények** lapon vár, lásd [Bővítmények](extensions.md#bekapcsolás).

Hálózat nélkül se szövege, se ikonja nincs. A következő indításkor újra próbálja.

Az exe nincs aláírva, ezért a SmartScreen rákérdez. A zip mérete és SHA-256 összege a [manifest.json](../../releases/win-x64/manifest.json) fájlban van.

## Linux

x86-64 vagy ARM64, legalább 2.31-es glibc (Ubuntu 20.04, Debian 11), X11 vagy Wayland.

| | |
| --- | --- |
| `tar.gz` | hordozható, magát frissíti; az első indítása olyan, mint Windowson |
| `.deb` | teljes, minden bővítménnyel; az `/usr/lib/sloppydisk` mappába kerül, az új verziót kézzel kell telepíteni |

A hordozhatóhoz `curl`, `tar`, OpenSSL 3 vagy 1.1.1 és `libxkbcommon` kell. Néhány bővítmény többet kér:

| | |
| --- | --- |
| Médialejátszó | GStreamer a base, good és libav bővítményeivel |
| Hálózat, Telefonok | GVfs: `gvfs`, `gvfs-backends`, a megosztásokhoz `gvfs-fuse` |
| Tallózás gombok | `zenity` vagy `kdialog` |

Ami ott másképp van: a meghajtók csatolási pontok, az **Attr** oszlop a jogosultsági biteket mutatja, a parancsikon szimbolikus link, a lomtár az asztali környezeté. A jelszavak mentéséhez [mesterjelszó](settings.md#a-bővítmények-titkainak-tárolója) kell. Az ablakból kifelé még nem lehet fájlt húzni.

## Az adatmappa

Minden a program melletti `data` mappában van. A `.deb` csomagból telepítve ez a `~/.local/share/sloppydisk`.

| | |
| --- | --- |
| `config` | beállítások, gombsorok, szabályok, mentett keresések, titkok; csak ezt érdemes menteni |
| `cache` | ikonok és bélyegképek, bármikor törölhető |
| `langs`, `styles`, `extensions` | a kiadással jönnek, a frissítés felülírja őket |

Ha másik gépre viszed, másold át a mappát. A Windows-fiókkal titkosított jelszavak nem mennek vele, ezért előbb állíts be mesterjelszót.

## Frissítés

A program hetente egyszer összeveti a közzétett listát a sajátjával, és letölti azokat a csomagokat, amelyeknek változott a hash-e. A következő induláskor lépnek életbe, egyszerre. Az időköz a **Beállítások, Névjegy** lapon van, *Soha* is lehet. A **Súgó, Frissítések keresése** azonnal elvégzi.

A beállításaidhoz nem nyúl.

## Eltávolítás

Töröld a mappát. A registrybe semmi nem kerül. A `.deb` az `apt remove sloppydisk` paranccsal megy el, a saját mappád megmarad.
