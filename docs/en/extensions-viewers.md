# Viewers

[Contents](README.md) · [Extensions](extensions.md) · [File tools](extensions-files.md) · [Panels and views](panels.md#quick-view) · [Magyarul](../hu/extensions-viewers.md)

[Text viewer](#text-viewer) · [Image viewer](#image-viewer) · [3D model viewer](#3d-model-viewer) · [Media player](#media-player) · [Folder overview](#folder-overview) · [File metadata](#file-metadata)

They work in the [quick view](panels.md#quick-view): `Ctrl+Q`, `Ctrl+Shift+Q`, or `F3` when no program is set for the file.

## Text viewer

![Source code](../../screenshots/code.png)

| | |
| --- | --- |
| Text | UTF-8, UTF-16 and the single-byte code pages, recognised by the content |
| Source code | about 46 languages and formats in colour, from Rust and Python to ini, diff, subtitles and G-code |
| Markdown | as a page, with tables, task lists, footnotes and pictures; *Source* shows the raw text |
| Documents | `docx` `docm` `dotx` `dotm` `odt` `ott` `fodt` `rtf` `epub` `pdf` |

![Markdown](../../screenshots/markdown.png)

Embedded pictures are shown, links can be clicked, text can be selected and copied. In the search field `Enter` goes to the next hit, `Shift+Enter` to the previous one.

Of a PDF you get the text, not the layout. A scanned one has no text, and the viewer says so. Files locked with a password are not opened.

Above 8 MB there are no colours and no wrapping, and a text is cut at 64 MB.

Which files belong here is a list: **Preferences, Text viewer** has the extensions for text, Markdown and documents. Add your own there.

## Image viewer

![Thumbnails and a picture](../../screenshots/pictures.png)

`png` `jpg` `gif` `bmp` `webp` `ico` `tga` `tif`, up to 512 MB. The wheel zooms where the pointer is, dragging moves the picture, a double click switches between 100% and the whole. Photos are turned the way the camera noted it.

The thumbnails of the panels come from here too.

With a program set for images, `F3` starts that one. *Images open in* in the [settings](settings.md#programs) turns it round.

## 3D model viewer

![3D model](../../screenshots/model.png)

| | |
| --- | --- |
| Meshes | `stl` `obj` `ply` `off` `3mf` `amf` |
| Scenes | `gltf` `glb` `fbx` `dae` `usd` `usda` `usdc` `usdz` `wrl` `vrml` `x3d` `x3dv` |
| CAD | `step` `stp` `p21` `iges` `igs` `dxf` |

The left button turns the model, the right or the middle one moves it, the wheel zooms, a double click brings back the whole.

Draco and meshopt compression in glTF, USD scenes that refer to other files, VRML 1, binary DXF and ACIS solids are not read. If only a part of a file had to be left out, the status line tells which.

## Media player

Video: `mp4` `m4v` `mov` `mkv` `webm` `avi` `wmv` `asf` `mpg` `mpeg` `mpe` `ts` `m2ts` `mts` `vob` `3gp` `3g2` `flv` `ogv`. Sound: `mp3` `m4a` `m4b` `aac` `flac` `wav` `wma` `ogg` `oga` `opus` `aif` `aiff` `ac3` `ec3` `amr` `mka` `mp2` `ape` `wv`.

On Windows it uses the codecs of the system. If those fail and VLC, mpv, MPC-HC or MPC-BE is installed, it plays inside the panel with that. On Linux GStreamer does the work.

An opened file stands at its first frame. It can start by itself, with or without sound: **Preferences, Media player**.

## Folder overview

![Folder overview](../images/folder-overview.png)

`Ctrl+Q` on a folder: what is in it and in its subfolders, by kind. A click on the ring changes between number and size. Linked folders are not followed, and it does not work on servers or inside archives.

## File metadata

![Column settings](../../screenshots/columns.png)

Data stored in the files as columns of the list: the camera and the exposure of a photo, artist and album, length and codec of a video, author of a document, signature, architecture and requested rights of a program, permissions, the address a file was downloaded from.

Right click the header, **Column settings**, and search for what you need. *Discover in this folder* lists the fields that the files there actually have. Columns are separate for the two panels, and a [saved view](panels.md#views) keeps them.

Files that are only in the cloud stay there; nothing is downloaded for a column.

On Windows the property fields of the system are in the list too, named in the language of Windows. These and the signatures are missing on Linux.
