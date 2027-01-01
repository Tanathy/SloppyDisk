# Troubleshooting

[Contents](README.md) · [Installing](install.md) · [Settings](settings.md) · [Magyarul](../hu/troubleshooting.md)

## No texts and no icons

The data did not come down at the first start. The files are at `raw.githubusercontent.com`, something between may block them. Start it again with a network, or fetch the packages by hand and unpack them: [data.zip](../../data/releases/data.zip) into `data`, each extension into `data/extensions/<name>`. On Linux it is the same with the `tar.gz` files.

## An extension does not load

**Preferences, Extensions** says why, above the list. Usually it was left from another version: the program and the extensions have to come from the same release. Tick it off, delete its folder in `data/extensions`, and download it again with *Check*.

## Every update fails

The folder of the program has to be writable, so Program Files is no good. Transfer and unpacking are done by the `curl` and `tar` of the system; both are part of Windows 10 and 11.

## F3 starts a missing program

On Windows images go to IrfanView unless you say otherwise. Choose *Built-in viewer* or another program under **Preferences, Programs**.

## No picture or sound

On Windows the media player uses the codecs of the system. What they do not know needs VLC, mpv, MPC-HC or MPC-BE installed, found with *Discover programs*. On Linux the GStreamer plugins are missing.

## Recovery and disk cloning see no disk

Raw access needs administrator rights, root on Linux. Start Sloppy Disk that way. Files can then be dragged only between programs that run as administrator too.

## Passwords are gone

The vault is tied to the Windows account it was made with. After a reinstall or on another PC it does not open. Delete `data/config/secrets.vault` and enter them again, this time maybe with a [master password](settings.md#vault-of-the-extensions-secrets).

## A server is refused

*The host key has changed*: either the server was reinstalled, or something stands between you and it. If you are sure it is the first, **Forget key** in the connection and save.

## Copying is slower than before

Look at the drives at the top of the queue. Too many operations on one of them, set by hand, slow each other down; *Auto* settles it. Strict verification reads everything back, that takes its time as well.

## A clean start

Quit, rename `data/config`, start again. Settings, button bars, rules and the vault are in there.

Anything else: [issues](https://github.com/Tanathy/SloppyDisk/issues). The version is in the title bar.
