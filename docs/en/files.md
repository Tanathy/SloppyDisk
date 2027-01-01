# File operations

[Contents](README.md) · [Panels and views](panels.md) · [Settings](settings.md) · [Magyarul](../hu/files.md)

[Copying and moving](#copying-and-moving) · [The queue](#the-queue) · [Files that already exist](#files-that-already-exist) · [Deleting](#deleting) · [Renaming](#renaming) · [Multi-Rename](#multi-rename) · [Attributes, comments, shortcuts](#attributes) · [Finding files](#finding-files) · [Comparing the panels](#comparing-the-panels)

## Copying and moving

`F5` copies, `F6` moves, to the folder of the other panel. Dragging does it too, with `Shift` it moves. Without a mark the item under the cursor goes.

| In the window | |
| --- | --- |
| To | can be rewritten; `D:\Backup\*.bak` or a new name for a single item renames on the way |
| Only these | masks, for folders |
| Rule set | what to do with [existing files](#files-that-already-exist) and what to leave out |
| Verification | *Off*, *Normal*: reads the copy back, *Strict*: flushes it to the disk first |
| Follow symlinks | copies what the link points to |
| Copy access rights | the permissions as well |

Files are written under a temporary name and get their own at the end, so a stopped copy never looks like a finished one. A file that could not be copied stays marked, and a list at the end says why, with a *Retry failed* button. If the target is full, the operation waits for space.

Within the same volume moving is a rename. Otherwise each source is deleted after its own copy is done.

`Shift+F5` duplicates in the same folder, `Shift+F7` makes a folder in the other panel, `Ctrl+C`, `Ctrl+X` and `Ctrl+V` work with other programs too.

## The queue

![File operations](../../screenshots/queue-dark.png)

Everything runs in the background. The tile on the button bar shows the progress, a click opens the window.

Operations on separate drives run together. On the same drive they queue up: a hard disk, a memory stick or a network share takes one at a time, an SSD as many as do not slow each other down. The program learns this from measuring. The number can be set by hand in the window, with *Auto* it is left alone.

Every row can be paused, started, removed or given a speed limit. Open a row for its files and rules.

Several copies from one slow drive read each file once and write it to every target from memory, see [Smart Cache](settings.md#smart-cache).

Closing the program with something unfinished asks first.

## Files that already exist

The rest goes on while these wait. The row in the queue opens to the list: *Replace*, *Replace older*, *Skip* or *Keep both, numbered*, for one or for all. Nothing happens until **Apply**. *Later ones too* answers for the files still to come.

To be asked less, make a [rule set](settings.md#filter-and-rules).

## Deleting

`F8` or `Delete` moves to the recycle bin, with `Shift` it deletes for good. The two can be swapped in the settings.

Files in use are left behind, the others go. The list shows which program holds them, and *Close program* asks it to quit, politely. Services and system processes cannot be closed from here.

## Renaming

`Shift+F6` renames the item under the cursor, `Shift+F4` makes a text file and opens it in the editor.

## Multi-Rename

![Multi-Rename](../../screenshots/multi-rename.png)

`Ctrl+M`, for the marked files or for a search result. The new names are in the list before anything happens.

| In the masks | |
| --- | --- |
| `[N]` `[E]` | name, extension |
| `[N1-3]` `[N3-]` `[N2]` | a part of it, by letters |
| `[C]` | counter; start, step and digits are beside it |
| `[P]` | name of the folder |
| `[YMD]` `[hms]` | date and time of the file |
| `\` | makes a folder: `[YMD]\[N]` |

Several replacements fit in one go: `ä|ö` in *Search for* and `ae|oe` in *Replace with*. With *Regular expression* on, `|` has its usual meaning.

*As text* turns the names into an editable text, one in a line. *Load names* takes them from a file, in the order of the list.

**Undo** takes back the last run while the window is open. Masks can be saved under a name.

## Attributes

**File, Attributes and date**: each can be on, off or left as it is, for everything inside the folders too. On Linux these are the read, write and run bits.

### Comments

`Ctrl+Z` writes one to the file under the cursor. They are kept in the `descript.ion` of the folder, and go along when the file is copied, moved or renamed here.

### Shortcuts to files

`Ctrl+Shift+F5` puts a shortcut into the other panel: an `.lnk` on Windows, a symbolic link on Linux.

## Finding files

![Find files](../../screenshots/find.png)

`Alt+F7`. Names by [mask](panels.md#masks), with or without subfolders, text or hex bytes inside, whole words, regular expression, UTF-16.

The **Advanced** tab has date, size, attributes, and duplicates: same name, same size or same content, in any combination. *Search in archives* looks into those the [Archives](extensions-files.md#archives) extension opens.

*Feed to listbox* puts the result into the panel, where it can be marked, copied, renamed like a folder. *Search in the results* narrows it further. Searches can be saved.

## Comparing the panels

`Shift+F2` marks in both panels what is newer there or missing from the other. *Compare panels, hide same files* leaves only the differences in the lists. Folders are not looked into, for that there is [Folder synchronization](extensions-files.md#folder-synchronization).

`Ctrl+L` counts the space taken by what is marked, `Alt+Shift+Enter` the size of every folder in the list.
