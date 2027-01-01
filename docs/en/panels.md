# Panels and views

[Contents](README.md) · [File operations](files.md) · [Shortcuts](shortcuts.md) · [Magyarul](../hu/panels.md)

[The window](#the-window) · [Going somewhere](#going-somewhere) · [Tabs](#tabs) · [Selecting](#selecting) · [Command line](#command-line) · [Quick search and filter](#quick-search-and-filter) · [Views](#views) · [Columns](#columns) · [Quick view](#quick-view) · [Terminal and third column](#terminal-and-third-column) · [Button bars](#button-bars)

## The window

![Two panels](../../screenshots/files.png)

Two panels, one of them active. Operations go from the active one to the other. `Tab` changes sides.

The line between the panels can be dragged, a double click on it makes them equal. Changes made in a folder by other programs show up by themselves.

| Menu | |
| --- | --- |
| File | what happens to files: open, view, copy, rename, delete, pack, attributes |
| Edit | the clipboard, and names, paths or details of the marked files as text |
| Mark | selecting, comparing the two panels, counting sizes |
| Go | folders, history, drives, tabs |
| Views | how a list looks, sorting, filters, quick view, trees, saved views |
| Tools | search, terminal, the windows of the extensions, Preferences |
| Help | updates, About |

## Going somewhere

| | |
| --- | --- |
| Drive buttons | above each panel; a right click opens the menu of the drive |
| Path | a click on a part goes there, a double click turns it into a text field |
| `Ctrl+G` | any path by typing, an archive or a file too |
| `Ctrl+D` | hotlist: folders with a name, in an order of your own, in submenus; *Edit the list* is in it |
| `Alt+Left`, `Alt+Right`, `Alt+Down` | back, forward, the list of visited folders |
| `Alt+F10` | directory tree in a window |
| `Ctrl+Left`, `Ctrl+Right` | the folder under the cursor in the left or the right panel |
| `Ctrl+\` | the root |
| `Ctrl+B` | branch view: everything from the subfolders in one list |

A drive that does not answer for 15 seconds turns pale yellow. You can go on working elsewhere meanwhile.

The folders, the tabs and the history are there again at the next start.

## Tabs

`Ctrl+T` opens one, `Ctrl+W` closes it, they can be dragged into another order. The right click menu has the rest: duplicate, rename, copy to the other panel, close the duplicates, reopen one that was closed.

*Lock tab* keeps the tab on its folder. With *Lock tab, folders may change* you can walk about in it.

## Selecting

| | |
| --- | --- |
| Right click | marks; drag with the button down to mark several |
| `Insert` | marks and steps |
| `Space` | the same, and counts the size of a folder |
| `Shift` with the arrows, `PageUp`, `Home` and so on | a stretch |
| `Ctrl` and click, `Shift` and click | one item, a stretch |
| `Num +`, `Num -` | mark or unmark by mask, with `Shift` files only |
| `Alt+Num +`, `Alt+Num -` | everything with the same extension |
| `Num *` | invert |
| `Num /` | the selection before the last operation |

If you prefer the left button, *Select with the left mouse button* is in the [settings](settings.md#general).

Hold the right button down for half a second, or press `Shift+F10`, for the context menu. On Windows this is the menu of Explorer, with the entries of the extensions on top. On Linux only the extensions have entries in it.

**Mark, Save selection to file** writes the full paths, one in a line. *Load selection from file* marks them again.

### Masks

`*` and `?` as usual, several separated by a space. What comes after `|` is left out: `*.jpg *.png|thumb*`. A mask that begins with `<` is a regular expression.

## Command line

Letters typed in a panel go to the line at the bottom. `Enter` runs it in the current folder, `Shift+Enter` leaves the console open. `cd` moves the panel.

`Ctrl+Enter` puts the name under the cursor into the line, `Ctrl+Shift+Enter` the full path, `Ctrl+P` the folder. `Ctrl+E` brings back the previous command, `Alt+F8` the last 50.

## Quick search and filter

`Ctrl+Alt` with letters (or `AltGr`) jumps to the first name that begins with them.

`Ctrl+S` filters the list while you type, masks work too. `Esc` ends it, `Ctrl+Shift+S` brings back the last one.

Under **Views, Filter** there are lasting ones: programs only, a mask, only what is marked.

## Views

![Panels above each other, tree and side bar](../../screenshots/layout.png)

| | |
| --- | --- |
| Full, Brief, Thumbnails | `Ctrl+F2`, `Ctrl+F1`, `Ctrl+Shift+F1` |
| Comment column | `Ctrl+Shift+F2`, see [comments](files.md#comments) |
| Folder tree | `Ctrl+F8`: the active panel turns into a tree |
| Separate folder tree | `Ctrl+Shift+F8`: one beside the panels, one for each, none |
| Panels above each other | instead of side by side |
| Side button bar | a second bar on the left |

*Save as view* gives a name to what you see: list, columns, sorting, trees, the position of the panels and the side bar. Saved views are at the bottom of the same menu and act on the active panel.

Thumbnails come from the viewer extensions. Without them every file has its icon.

### Colours by file type

Names can have a colour by their type: programs, archives, pictures and so on. Off at first, the switch and the list are under **Preferences, Display**. Name, masks and colour are all yours to change, the first row that matches wins. A mask that ends in `\` or `/` is for folders.

![Colours](../images/file-colours.png)

## Columns

![Column settings](../../screenshots/columns.png)

A right click on the header opens the menu. In **Column settings** the built-in ones (Ext, Size, Modified, Attr) can be switched off for both panels. With the [File metadata](extensions-viewers.md#file-metadata) extension there are many more, separately for each panel, and the list sorts by them as well.

Widths are set by dragging, a double click puts one back.

## Quick view

`Ctrl+Q` shows the file under the cursor in the place of the other panel, `Ctrl+Shift+Q` in a window of its own. What it can show depends on the [viewers](extensions-viewers.md) that are on. It works inside archives too, up to 512 MB a file.

`F3` does the same unless a program is set for that kind of file, see [Programs](settings.md#programs). What no viewer knows opens in the default application of the system.

## Terminal and third column

![Terminal](../../screenshots/terminal.png)

**Tools, Terminal** opens a console in the folder of the active panel, in a third column. The HEX editor, the server list, the API tester and a few others live there as well, each on a tab.

`Ctrl+Shift+C` or a right click copies what is selected.

## Button bars

Right click any command in the menus and choose *Pin*, or *Pin to the side bar*. Folders and programs can be dropped on a bar. Buttons are moved by dragging.

A button has its properties in its right click menu: command or program, arguments, start folder, label, icon, window size, administrator rights.

| In the arguments | |
| --- | --- |
| `%P` | current folder |
| `%T` | the folder of the other panel |
| `%N` | name under the cursor |
| `%S` | the marked files |
