# MISC: the power-on logo and the update pictures

U-Boot draws its pictures from the MISC partition's littlefs, as `config.ini` `[LOGO]` names
them. All seven here are ours, rendered by the shell's simulator in the boot screen's colours
(shell/README.md "Boot screen"):

| File | `config.ini` | Shown when (meaning of the stock picture) |
|---|---|---|
| `boot0_480x854.jpg` | `m_sLogoFile0` | power-on (`bootlogo 0 0 0 0`, first in the stock bootcmd): the boot screen at its first step, so the shell's live boot screen continues it |
| `updating.jpg` | `m_sLogoFile1` | an SD-card update is being written: keep the camera powered |
| `update_ok.jpg` | `m_sLogoFile2` | the update worked; the camera restarts |
| `update_fail.jpg` | `m_sLogoFile3` | the update failed; the camera restarts |
| `update_comf.jpg` | `m_sLogoFile4` | an update is on the card: install it? A cross over the left key, a tick over the right key, where the stock picture has them |
| `update_in_dc.jpg` | `m_sLogoFile5` | connect the car charger for the update; a tick over the right key |
| `boot_in_dc.jpg` | `m_sLogoFile6` | the battery is too low to start: connect the car charger |

Format, as the stock pictures: 480×854 baseline JPEG, 4:2:0, the 854×480 landscape picture
turned a quarter turn anticlockwise (the panel scans out portrait).

Regenerate after changing the boot screen or the pictures (`screens::boot_logo`,
`screens::MiscPicture`):

    cargo run -p shell --bin shell-sim -- --misc-pictures os/board/a800s/misc

Build MISC and an image that writes it:

    cargo run -p dtt-fwpack --release -- misc --stock STOCK_FW.bin \
        --file boot0_480x854.jpg=os/board/a800s/misc/boot0_480x854.jpg \
        --file updating.jpg=os/board/a800s/misc/updating.jpg \
        --file update_ok.jpg=os/board/a800s/misc/update_ok.jpg \
        --file update_fail.jpg=os/board/a800s/misc/update_fail.jpg \
        --file update_comf.jpg=os/board/a800s/misc/update_comf.jpg \
        --file update_in_dc.jpg=os/board/a800s/misc/update_in_dc.jpg \
        --file boot_in_dc.jpg=os/board/a800s/misc/boot_in_dc.jpg -o misc.img
    cargo run -p dtt-fwpack --release -- pack … --misc misc.img -o FW_DR2800.bin

U-Boot reads `updating.jpg` from the MISC it finds when an update starts, so the first update
that writes these pictures still shows the previous ones; the next one shows ours.

`config.ini` (the panel settings) and `factory.sh` are taken from the stock image at build time
and are never stored here (D9).
