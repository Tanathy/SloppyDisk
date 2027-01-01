# Extensions

[Contents](README.md) · [Viewers](extensions-viewers.md) · [File tools](extensions-files.md) · [Network](extensions-network.md) · [Disks](extensions-disks.md) · [Magyarul](../hu/extensions.md)

[All of them](#all-of-them) · [Switching them on](#switching-them-on) · [Your own](#your-own)

## All of them

*At start* marks the ten that the first start downloads.

| | At start | Where |
| --- | --- | --- |
| [Archives](extensions-files.md#archives) | yes | `Alt+F5`, `Alt+F9`, `Enter` on an archive |
| [File comparison](extensions-files.md#file-comparison) | yes | Tools, Files |
| [Folder synchronization](extensions-files.md#folder-synchronization) | yes | Tools, Files |
| [Checksums](extensions-files.md#checksums) | yes | Tools, Files |
| [Split and combine](extensions-files.md#split-and-combine) | yes | Tools, Files |
| [HEX editor](extensions-files.md#hex-editor) | | Tools, Files, or `Ctrl+Shift+F3` |
| [Duplicate image finder](extensions-files.md#duplicate-image-finder) | | Tools, Files; the context menu of folders |
| [Text viewer](extensions-viewers.md#text-viewer) | yes | `F3`, `Ctrl+Q` |
| [Image viewer](extensions-viewers.md#image-viewer) | | `F3`, `Ctrl+Q`, thumbnails |
| [3D model viewer](extensions-viewers.md#3d-model-viewer) | | `F3`, `Ctrl+Q`, thumbnails |
| [Media player](extensions-viewers.md#media-player) | | `F3`, `Ctrl+Q` |
| [Folder overview](extensions-viewers.md#folder-overview) | | `Ctrl+Q` on a folder |
| [File metadata](extensions-viewers.md#file-metadata) | yes | right click on the header of a panel |
| [Remote connections](extensions-network.md#remote-connections) | yes | *Servers* among the drives, `Ctrl+F` |
| [Network](extensions-network.md#network) | yes | *Network* among the drives |
| [Phones (MTP)](extensions-network.md#phones) | yes | a button for each device among the drives |
| [Network scan](extensions-network.md#network-scan) | | Tools, Network |
| [API tester](extensions-network.md#api-tester) | | Tools, Network |
| [Sockets](extensions-network.md#sockets) | | Tools, Network |
| [WebSocket](extensions-network.md#websocket) | | Tools, Network |
| [Recovery](extensions-disks.md#recovery) | | Tools, Disk; the context menu of a drive |
| [Disk cloning](extensions-disks.md#disk-cloning) | | Tools, Disk |

What is switched off leaves no menu entry, button or key behind.

## Switching them on

![Extensions](../../screenshots/preferences-extensions.png)

**Preferences, Extensions**. A tick downloads the extension if it is not here yet, and it works right away. *Check* compares them with the published ones and repairs what is missing or damaged. Archives, Media player and Text viewer have a page of settings in the same window.

With the `.deb` all 22 are on the disk already.

## Your own

A folder in `data/extensions` with an `extension.ini` in it is an extension. This one puts a command into the Tools menu and shows what a program prints:

```ini
name = Git log
group = files
type = tool
command = git -C %P log --oneline -50
label = Git log
key = Ctrl+Shift+G
output = pane
```

| Type | |
| --- | --- |
| `tool` | runs `command`; with `output = pane` in the third column |
| `source` | a folder made by a program: `list` prints one item in a line: name, `d` for a folder or `f` for a file, a note, with tabs between them |
| `column` | a column of the list: `command` prints the name of each file, a tab, and the value |
| `preview` | quick view for the masks in `formats` |
| `native` | a library in Rust against [`sc_api`](../../source/crates/sc_api/src/lib.rs); has to be built together with the program |

`%F` is the file, `%N` its name, `%P` the folder, `%T` the folder of the other panel, `%S` the marked files. The ones in [extensions](../../extensions) are all of the native type.
