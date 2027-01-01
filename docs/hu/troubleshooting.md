# Hibaelhárítás

[Tartalom](README.md) · [Telepítés](install.md) · [Beállítások](settings.md) · [In English](../en/troubleshooting.md)

## Nincs szöveg és ikon

Az első indításkor nem jött le az adat. A fájlok a `raw.githubusercontent.com` címen vannak, útközben valami tilthatja. Indítsd újra, ha van hálózat, vagy töltsd le kézzel, és csomagold ki: a [data.zip](../../data/releases/data.zip) a `data` mappába megy, a bővítmények egyenként a `data/extensions/<név>` mappába. Linuxon ugyanez a `tar.gz` fájlokkal.

## Egy bővítmény nem töltődik be

A **Beállítások, Bővítmények** lapon a lista fölött ott az ok. Általában másik verzióból maradt ott: a programnak és a bővítményeknek ugyanabból a kiadásból kell származniuk. Kapcsold ki, töröld a mappáját a `data/extensions` alól, és töltsd le újra az *Ellenőrzés* gombbal.

## Minden frissítés elakad

A program mappájának írhatónak kell lennie, a Program Files tehát nem jó. A letöltést és a kicsomagolást a rendszer `curl` és `tar` programja végzi; a Windows 10-ben és 11-ben mindkettő benne van.

## Az F3 olyan programot indít, ami nincs

Windowson a képek az IrfanView-hoz mennek, amíg mást nem mondasz. Válaszd a *Beépített néző* pontot vagy másik programot a **Beállítások, Programok** lapon.

## Nincs kép vagy hang

Windowson a médialejátszó a rendszer kodekjeit használja. Amit azok nem ismernek, ahhoz telepített VLC, mpv, MPC-HC vagy MPC-BE kell, a *Programok felderítése* megtalálja. Linuxon a GStreamer bővítményei hiányoznak.

## A helyreállítás és a klónozás nem lát lemezt

A nyers hozzáféréshez rendszergazdai jog kell, Linuxon root. Így indítsd a Sloppy Disket. Fájlt ilyenkor csak olyan programmal lehet húzva cserélni, amelyik szintén rendszergazdaként fut.

## Eltűntek a jelszavak

A tároló ahhoz a Windows-fiókhoz kötődik, amelyikkel készült. Újratelepítés után vagy másik gépen nem nyílik ki. Töröld a `data/config/secrets.vault` fájlt, és írd be újra őket, ezúttal talán [mesterjelszóval](settings.md#a-bővítmények-titkainak-tárolója).

## Visszautasít egy szervert

Ha megváltozott a szerver kulcsa, akkor vagy újratelepítették, vagy valami közétek állt. Ha biztos vagy az elsőben, a kapcsolatnál nyomd meg a **Kulcs elfelejtése** gombot, és mentsd el.

## Lassabb a másolás, mint régen

Nézd meg a meghajtókat a várólista tetején. Ha kézzel túl sok művelet van beállítva az egyikre, egymást lassítják; az *Auto* rendezi. A szigorú ellenőrzés mindent visszaolvas, az is időbe telik.

## Tiszta lap

Lépj ki, nevezd át a `data/config` mappát, és indítsd újra. Ebben vannak a beállítások, a gombsorok, a szabályok és a titkok.

Bármi más: [issues](https://github.com/Tanathy/SloppyDisk/issues). A verzió a címsorban van.
