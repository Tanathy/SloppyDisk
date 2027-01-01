# Release notes

## 0.97a

2027-01-01

- Text viewer: source code in colour, Markdown as a page, docx, odt, rtf, epub and pdf, on F3 and in the quick view. Comes with the first start, and what counts as text is a list.
- Folder synchronization, File comparison, Checksums, Split and combine: four new extensions, in the first download too.
- The menus are in a new order, with a Views menu. The look of the panels can be saved there under a name.
- Panels above each other, a folder tree beside the panels for one or both, a second button bar on the left, quick view in its own window, a list of only the marked files.
- File names in colour by type. The list is yours to edit, and it is off at first.
- Any menu command can be pinned to a button bar with the right button. Find files is there from the start.
- Tabs, folder history and hotlist: tabs are kept in both panels and can be renamed, locked, dragged and reopened; the history survives a restart; the hotlist has names, order and submenus.
- Folders refresh by themselves when another program changes them.
- Comparing the two panels, comments in descript.ion, attributes and dates, shortcuts into the other panel, names and paths to the clipboard, Shift+Enter for a console that stays open.
- Multi-rename: the names as an editable text or from a file, several replacements at once, folders made from the name.
- HEX editor: its key is Ctrl+Shift+F3. Ctrl+F3 sorts by name, so the old one never worked.
- Documentation in English and Hungarian.

## 0.96c

2026-12-30

- New text beside the Ko-fi button, in every language.

## 0.96b

2026-12-30

- Ko-fi button with its cup on the About page.

## 0.96a

2026-12-30

- Encryption, hashes and TLS come from the system: CNG and SChannel on Windows, OpenSSL on Linux. Certificates are checked by the system too, on Windows with revocation.
- Linux: OpenSSL 3 or 1.1.1 is required.
- SFTP and SCP still bring their own OpenSSL.
- The licence file is a third of its former size.
- The list sorts by metadata columns too, by value: sizes, dates and numbers in their own order. Files without a value stay at the end.
- Text typed right after F7 is no longer lost.
- The question at closing counts every unfinished task and says how many wait for a decision.
- Long tab titles of the third column wrap onto more lines.
- Columns that stay empty in a list, such as Servers, are not shown.

## 0.95b

2026-12-30

- What an extension's window asks for happens at once. The summary of the duplicate image finder, among others, only opened when the mouse was moved.
- Duplicate image finder: a folder row that is still empty is no longer called a missing folder.

## 0.95a

2026-12-30

- Duplicate image finder, in place of Duplicate images: rotated and mirrored copies are found, and cut-outs with far fewer false finds. Two pictures can be compared side by side, with a dividing line or with a loupe. An overview by folder, rules for which copy to keep, and a summary before anything is deleted. An installed Duplicate images is replaced by itself, and its keys and buttons stay.
- Archives, pictures, 3D model files, JSON, HTTP, FTP and WebSocket run on our own code. Outside libraries remain for cryptography only, plus libc.
- Changing an archive with a password: the added files were stored without encryption, and a 7z was rewritten without any. They now get the password of the archive; without it the archive is left alone. **Archives with a password that were changed in an earlier version should be packed again.**
- Zip passwords with accented letters are also tried in the code pages of the system.
- Pictures and thumbnails stand upright by their Exif orientation. More kinds of TIFF open.
- Media player: the picture of the previous file no longer stays on when a sound file is opened.
- API tester: Stop also ends a running request and a silent stream.
- Linux: the OAuth sign-in opens the browser.
- Packing zst is slower than before, 2 to 4 times per core.
- Licences of the components used: About page, and `data/licenses`.

## 0.94b

2026-12-29

- Linux: the first click after moving or resizing the window is no longer lost.
- Linux, X11: resizing by the bottom right corner no longer presses the Quit button beneath it.
- Linux: Preferences names the master password as the encryption of saved secrets, not the Windows account.
- Linux: a terminal tab without a title carries the name of the shell.
- Tested on Ubuntu 26.04 with GNOME, on Wayland and X11.

## 0.94a

2026-12-29

- Disk cloning shows both disks as a map of blocks while it runs: free, waiting, copied, verified, faulty. It can be paused, can put the machine to sleep or shut it down when done, and saves a report.
- The file operations window has one button, which puts it away; the job goes on in the toolbar. A delete no longer opens the window, and a new job does not bring it back or resize it.
- Progress bars stay in place when the file names change length.
- Max. MB/s shows the peak of the graph while no limit is set, for packing and unpacking too. A speed limit now counts MB the way the graph does.
- The vertical scroll bar takes no room. It appears over the content near the right edge.
- One pixel between cards, buttons and the edge of the window, in every window but the main one.
- Tool windows can no longer be minimized to a stub above the taskbar.
- The file list no longer jumps back to the cursor when the folder is reread during scrolling.
- Linux: the app talks to Wayland and X11 with its own code. The program is a quarter smaller, and `libxkbcommon-x11` is no longer needed.

## 0.93a

2026-12-26

- Disk cloning: the source and the target are picked from tiles. One tile per disk with an icon of its kind (NVMe, SATA SSD, hard disk, USB, SD card, virtual disk), and beneath the open one the whole disk and its partitions. A line under them says what goes where.
- A clone keeps the partition numbers of its source. They used to be renumbered by place, and a disk started by a BIOS GRUB did not boot from its clone when the two orders differed.
- The boot loader before the first partition of an MBR disk is copied also when a partition after it grows or moves.
- Tested: an Ubuntu clone boots with BIOS and with UEFI in a virtual machine. Windows has not been booted from a clone yet.

## 0.92a

2026-12-26

- Quick view and F3 inside archives; images can be zoomed and panned.
- Updates are checked weekly, every two weeks, monthly or never, and take effect together at the next start. The title bar shows the version.
- Thumbnails come from one queue and at most about 600 stay in memory. Folders of 100,000 files take less memory and step faster.
- 7z and xz are packed on several threads, within a limit of the free memory. Picture comparison and the text search of the recovery are faster.
- Cancelling an archive job in the middle of a file ends it.
- Linux: files opened from archives and servers go to a temp folder only the user can read.
- A failed upload of a file edited on a server is reported.

## 0.90c

2026-12-26

- Disk cloning: whole disks and partitions onto disks or into VHD, VHDX and VMDK files, and back.
- Folder overview: files of a folder and its subfolders by kind, in the quick view.
- 16 more languages, 24 in all. The first start takes the one closest to the system's.
- Fields, dropdowns and state columns are as wide as their texts in every language.
- A jump to a file is no longer lost when the folder is reread before it is drawn.

## 0.90b

2026-12-25

- Linux builds for x86-64 and ARM64: a portable tar.gz that updates itself, and a .deb with a menu entry.
- Mount points, trash, permissions, copy engine and drive speed test on Linux.
- All extensions on both systems: media through GStreamer, phones and network shares through GVfs.

## 0.90a

2026-12-25

- New look for every window and view.
- 3D model viewer.
- The list no longer jumps to the cursor when the folder is reread. Long paths wrap in the pick lists.
- File icons are cached for 30 days.

## 0.89g

2026-12-25

- Quick view plays video and audio.
- Searchable columns.
- Server groups.
- Drive speed test.

## 0.89e

2026-12-25

- Delete goes on past files in use: the job window and the summary name the program that holds them, with *Close program* and *Retry failed*.
- *Add to queue* is gone from the dialogs: the queue schedules by device on its own.
- Column settings in the header menu: Ext, Size, Modified and Attr can be hidden.
- Jobs window with per-drive scheduling, Smart Cache for slow sources.
- Touch scrolling.

## 0.89d

2026-12-23

- Smaller exe: the app holds no image decoders, the extensions make the thumbnails.
- Quick view opens for any file and says when there is nothing to show.
- Automatic update at start: the packages whose hash differs from the repo's are downloaded.
- Duplicate images: a caption or a line drawn on one of two pictures is found, and every changed region gets its own frame.
- Network scan: maker table built from the public IEEE lists.
- Recovery: a stopped scan is saved.
- Ko-fi link on the About page.

## 0.89c

2026-12-21

- Updates from the release manifest: exe, data and extensions, each by its package hash. A lone exe fetches its data and the default extensions at the first start.
- Help menu: Check for updates, About.
- Hidden entries are drawn dimmed.
- Duplicate images: search and results on tabs, each group as a row of tiles, the selected picture large beside it.

## 0.89b

2026-12-21

First public version.
