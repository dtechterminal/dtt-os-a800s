# MISC: the power-on logo

`boot0_480x854.jpg` is the logo U-Boot draws at power-on (`bootlogo 0 0 0 0`, first in the
stock bootcmd) from the MISC partition's littlefs, as `config.ini` `[LOGO]` `m_sLogoFile0`
names it. It is the shell's boot screen at its first step (shell/README.md "Boot screen"):
the DTT mark, "DTT OS" and the boot bar on "Starting bootloader", so the shell's live boot
screen continues it.

Format, as the stock logo: 480×854 baseline JPEG, 4:2:0, the 854×480 landscape picture turned a
quarter turn anticlockwise (the panel scans out portrait).

Regenerate after changing the boot screen:

    cargo run -p shell --bin shell-sim -- --uboot-logo os/board/a800s/misc/boot0_480x854.jpg

Build MISC and an image that writes it:

    cargo run -p dtt-fwpack --release -- misc --stock STOCK_FW.bin \
        --file boot0_480x854.jpg=os/board/a800s/misc/boot0_480x854.jpg -o misc.img
    cargo run -p dtt-fwpack --release -- pack … --misc misc.img -o FW_DR2800.bin

Every other MISC file (`config.ini` with the panel settings, `factory.sh`, the update pictures)
is taken from the stock image at build time and is never stored here (D9).
