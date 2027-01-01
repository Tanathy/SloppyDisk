# Installing

[Contents](README.md) · [Panels and views](panels.md) · [Settings](settings.md) · [Magyarul](../hu/install.md)

[Windows](#windows) · [Linux](#linux) · [The data folder](#the-data-folder) · [Updates](#updates) · [Removal](#removal)

## Windows

Windows 10 or 11, 64-bit. The [zip](../../releases/win-x64/sloppydisk-win-x64.zip) holds a single exe. Put it in a folder you can write to, not in Program Files.

At the first start it downloads the languages, the styles and ten extensions next to itself: Archives, Checksums, File comparison, File metadata, Folder synchronization, Network, Phones, Remote connections, Split and combine, Text viewer. The other twelve wait under **Preferences, Extensions**, see [Extensions](extensions.md#switching-them-on).

Without a network it has neither texts nor icons. It tries again at the next start.

The exe is not signed, so SmartScreen asks about it. Its size and SHA-256 are in [manifest.json](../../releases/win-x64/manifest.json), for the zip.

## Linux

x86-64 or ARM64, glibc 2.31 or newer (Ubuntu 20.04, Debian 11), X11 or Wayland.

| | |
| --- | --- |
| `tar.gz` | portable, updates itself; the first start is the same as on Windows |
| `.deb` | complete, with every extension; goes to `/usr/lib/sloppydisk`, a new version has to be installed by hand |

The portable one needs `curl`, `tar`, OpenSSL 3 or 1.1.1 and `libxkbcommon`. Some extensions want more:

| | |
| --- | --- |
| Media player | GStreamer with its base, good and libav plugins |
| Network, Phones | GVfs: `gvfs`, `gvfs-backends`, and `gvfs-fuse` for the shares |
| Browse buttons | `zenity` or `kdialog` |

What is different there: drives are mount points, the **Attr** column shows the permission bits, a shortcut is a symbolic link, and the recycle bin is that of the desktop. Saved passwords need a [master password](settings.md#vault-of-the-extensions-secrets). Files cannot be dragged out of the window yet.

## The data folder

Everything lives in `data`, next to the program. Installed from the `.deb`, it is `~/.local/share/sloppydisk`.

| | |
| --- | --- |
| `config` | settings, button bars, rules, saved searches, the vault; the only one worth backing up |
| `cache` | icons and thumbnails, can be deleted any time |
| `langs`, `styles`, `extensions` | come with the release, an update overwrites them |

To move it to another PC, copy the folder. Passwords encrypted with the Windows account stay behind: set a master password first.

## Updates

Once a week the program compares the published list with its own, and downloads the packages whose hash has changed. They take effect at the next start, all together. The period is under **Preferences, About**, *Never* included. **Help, Check for updates** does it at once.

Settings are not touched.

## Removal

Delete the folder. Nothing goes into the registry. The `.deb` leaves by `apt remove sloppydisk`, the user's own folder stays.
