# File tools

[Contents](README.md) · [Extensions](extensions.md) · [Viewers](extensions-viewers.md) · [File operations](files.md) · [Magyarul](../hu/extensions-files.md)

[Archives](#archives) · [Folder synchronization](#folder-synchronization) · [File comparison](#file-comparison) · [Checksums](#checksums) · [Split and combine](#split-and-combine) · [HEX editor](#hex-editor) · [Duplicate image finder](#duplicate-image-finder)

Except for the archives, all of them are under **Tools, Files**.

## Archives

| | |
| --- | --- |
| Opens and packs | `zip` `7z` `tar` `tar.gz` `tar.bz2` `tar.xz` `tar.zst` `gz` `bz2` `xz` `zst` |
| Opens only | `jar`, and sets in volumes from their first part, `.001` |

`Enter` opens an archive like a folder. Files can be copied out of it and into it, and deleted from it; renaming and new folders are not possible inside. `gz`, `bz2`, `xz` and `zst` by themselves hold a single file and cannot be changed, and neither can a set in volumes.

`Alt+F5` packs what is marked into the other panel. The window asks for the format, the level (0 to 9) and a password, which `zip` and `7z` can have. *Split into volumes* cuts the result to a size. *Separate archives* makes complete `zip` files instead, each of them opens without the others.

| | |
| --- | --- |
| `Alt+Shift+F5` | packs, then deletes the originals |
| `Alt+F9` | unpacks into the other panel |
| `Alt+Shift+F9` | tests |

Files put into a protected archive get its password. The format offered first is under **Preferences, Archives**.

## Folder synchronization

![Folder synchronization](../../screenshots/folder-sync.png)

It starts with the folders of the two panels. **Compare** lists what differs, with an arrow for the direction; a click on the arrow changes it, `Ctrl+Left` and `Ctrl+Right` do it for the marked rows.

| | |
| --- | --- |
| Only these | [masks](panels.md#masks) |
| With subfolders | |
| Compare content | reads both files instead of trusting size and date |
| Ignore date | only the size counts |
| Right becomes a copy of left | what is missing from the left is deleted on the right |

Dates within two seconds are equal, FAT does not store them more precisely. **Synchronize** shows how many files go where and how many are deleted, and waits for a yes. The work runs in the [queue](files.md#the-queue), deleted files go to the recycle bin.

A pair of folders can be saved with its options. *Compare files* opens the two versions of a row in the File comparison.

## File comparison

![File comparison](../../screenshots/file-compare.png)

Takes the two marked files. If there is one, its namesake in the other panel is the second.

| | |
| --- | --- |
| `F7`, `F8` | previous, next difference |
| `Alt+Left`, `Alt+Right` | copies the block to that side |
| `Enter`, `Insert`, `Delete` | edits, inserts, deletes a line |
| `Tab` | the other side |
| `Ctrl+Z`, `Ctrl+Y`, `Ctrl+S` | undo, redo, save |

*Only differences*, *Ignore case* and *Ignore spaces* change what is shown. Saving keeps the encoding and the line ends of the file, and refuses if another program has changed it in the meantime.

Texts up to 64 MB. Anything else is compared *Byte by byte*, without editing.

## Checksums

![Checksums](../../screenshots/checksums.png)

**Create checksums** for the marked files and folders: CRC-32 (`.sfv`), MD5, SHA-1, SHA-256, SHA-384 or SHA-512, in one file or one beside each. To check a download, paste the published value into *Compare with*.

**Verify checksums** on such a file goes through its list and says which ones are correct, different or missing. Besides `.sfv` it reads the output of `sha256sum` and its relatives, the BSD form, and files called `SHA256SUMS`.

## Split and combine

![Split file](../../screenshots/split.png)

Cuts a file into `name.001`, `name.002` and so on, with a `name.crc` that holds the original name, size and checksum. The sizes offered run from the 1.44 MB floppy to the DVD, any other can be typed in.

To put it together, stand on any of the parts. If there is a `.crc`, the result is checked against it.

## HEX editor

![HEX editor](../../screenshots/hex.png)

`Ctrl+Shift+F3`, in the third column, up to 256 MB.

`Tab` steps between the hex and the text side, `Insert` changes between inserting and overwriting. *Offset* jumps to a position, *Find* takes hex bytes or text. `Ctrl+Z` and `Ctrl+Y` undo and redo, `Ctrl+S` saves, `Ctrl+Shift+S` under another name.

## Duplicate image finder

![Duplicate image finder](../../screenshots/duplicates.png)

Finds the copies of a picture when the size, the quality or the format is another, and also when it was turned or mirrored. Reads `jpg` `png` `gif` `bmp` `webp` `tif` `ico` `tga`.

**Folders** has what to search. A folder with *Keep everything here* is compared with the others, but nothing is marked in it for deletion. *Cut-outs* looks for parts of larger pictures, and takes longer. *Keep first* decides which one stays of a group: the one in a given folder, of the highest resolution, the largest or the oldest, in the order you set.

| Match | |
| --- | --- |
| Copies only | the same picture |
| Copies and close variants | small corrections too |
| Everything alike | shots of the same scene; here the differences are framed |

In **Results** two pictures can be seen side by side, with a dividing line, or under a loupe. *Not duplicates* leaves out a group from later searches too, until *Show again*. What is marked goes to the recycle bin or to a folder, after a summary; *List in panel* hands it over to the file list.

The time grows with the square of the number of pictures. A hundred thousand of them is a long search.
