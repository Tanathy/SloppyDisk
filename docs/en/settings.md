# Settings

[Contents](README.md) · [Shortcuts](shortcuts.md) · [Extensions](extensions.md) · [Troubleshooting](troubleshooting.md) · [Magyarul](../hu/settings.md)

[General](#general) · [Display](#display) · [Fonts](#fonts) · [Programs](#programs) · [IO operations](#io-operations) · [Shortcuts](#shortcuts) · [Extensions](#extensions) · [Filter & rules](#filter-and-rules) · [About](#about)

`F9`, or **Tools, Preferences**. Every change works at once, there is nothing to save. Extensions with settings of their own have a tab under About.

## General

![General](../../screenshots/preferences-general.png)

| | Default | |
| --- | --- | --- |
| Language | that of the system | 24 of them |
| Confirm delete | on | |
| F8 / Delete moves to the recycle bin | on | off: `F8` deletes for good and `Shift+F8` uses the bin |
| Select with the left mouse button | off | on: dragging draws a frame, and the right button opens the menu |
| Space moves to the next row | on | |

### Vault of the extensions' secrets

Passwords, keys and the whole workspace of the API tester are in one encrypted file, `data/config/secrets.vault`.

| Encryption | |
| --- | --- |
| Windows account | the default on Windows; opens only for the same user on the same PC |
| Master password | asked once in each run, works on any machine; the only one on Linux |

A forgotten master password cannot be replaced, the content is lost with it.

## Display

| | Default | |
| --- | --- | --- |
| Button bar icons | 32 px | 16, 24 or 32 |
| Button bar when it does not fit | one row, scroll | or at most two rows |
| Labels under the icons | on | |
| Style | Dark | or Light |
| Show hidden files | off | `Ctrl+H` too |
| Folders first | on | |
| Colours by file type | off | [the list](panels.md#colours-by-file-type) |

## Fonts

| | Default | |
| --- | --- | --- |
| Application font | built in | any installed font, or a `.ttf` from the folder of the program |
| Terminal font | that of the system | monospaced ones are worth choosing |
| Terminal font size | 14 | 8 to 32 |

## Programs

What `F3` and `F4` start. *Discover programs* looks for 45 well-known free viewers, players and editors and offers what it has found.

| | Default | |
| --- | --- | --- |
| Images open in | external viewer | or the built-in one; there is a choice only with the [Image viewer](extensions-viewers.md#image-viewer) on |
| Image viewer (F3) | IrfanView on Windows | |
| Video player (F3) | the default application | |
| Other files (F3) | empty | texts then open in the [Text viewer](extensions-viewers.md#text-viewer) |
| Editor (F4) | Notepad on Windows | |
| Run in the built-in terminal | off | for Vim, Neovim, nano |
| Embed in the third column | off | only classic Windows programs, not those from the Store |

In the arguments `%F` is the file, `%N` its name, `%P` the folder, `%T` the folder of the other panel, `%S` the marked files.

## IO operations

![IO operations](../../screenshots/preferences-io.png)

**Drives** shows the measured speed of each. *Test* writes and reads temporary files, at most 4 GB and three seconds each way. The queue uses these figures, and corrects them while copying.

| | Default | |
| --- | --- | --- |
| Speed limit | no limit | for each operation; can be changed in the queue as well |
| Verification | off | see [Copying](files.md#copying-and-moving) |
| Verify files up to | all files | |

### Smart Cache

| | Default | |
| --- | --- | --- |
| Memory for slow drives | 4 GB | never more than half of the free memory |
| Files up to | 16 MB | larger ones are copied directly |
| Slow drives | by type | or by measured speed |

## Shortcuts

Click a key, then press the new one. It is taken away from the command that had it. The `×` leaves a command without a key. The search field finds commands by name and by key. All of them are on [their own page](shortcuts.md).

## Extensions

![Extensions](../../screenshots/preferences-extensions.png)

On and off, and downloading those that are not here yet. See [Extensions](extensions.md).

## Filter and rules

Rule sets tell what happens to files that already exist, and what is never copied. The copy window remembers the one used last.

The grid compares the new file with the existing one: newer, older or same date against larger, smaller or same size. Each of the nine cells can be *Ask*, *Overwrite*, *Skip* or *Rename*; at first all of them ask. With the same date and size the content is compared, and files that are equal are skipped.

| | |
| --- | --- |
| Compared date | modified, created or last access |
| Per extension | a grid of its own for a mask, `*.log *.tmp` |
| Ignore list | names that are not copied; a `\` at the end is for folders, `node_modules\` |
| Empty placeholder on target | the ignored file is made there, with nothing in it |

## About

Version, licences, and **Automatic updates**: weekly, every 2 weeks, monthly or never. Packages installed by the system do not have this row.
