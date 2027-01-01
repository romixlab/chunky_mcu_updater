# chunky_ww_cli

The chunky update commands for the `ww` command line of [wire_weaver](https://github.com/vhrdtech/wire_weaver): `flash` (delta, trial, confirm), `status`, `confirm`, `revert` and `reboot`, on a device that serves `ww_dfu` with chunky's `chunky_ww`. The `ww-chunky` binary (`ww_chunky/`) runs them.

## Devices with two slots

The application receives the new firmware while it runs, and the old one stays until the new one is complete. When the device resets or the link is lost during the download, `flash` prints `link`, finds the device again and prints `resume` when it goes on. What the device already has is not sent again.

`flash` gives up when one search for the device takes too long, when the link is lost 9 times in a row without progress, or after 10 minutes without the device in all. The error names the cause and says that the device still runs its old firmware. Run the same command again to send the rest. If the device was lost while it checked the new firmware, the error says that either one may run.

If the device resets by itself once the new firmware is staged, the trial has started already and `flash` waits for its confirm, also with `--no-reboot`.

## Devices with one slot

A device with one slot reboots into its bootloader, which writes the new firmware over the old one and starts it. There is no trial and no way back to the old firmware.

When the update stops half way (a lost link, a power cut, Ctrl-C), the device waits in its bootloader. Run the same command again and it goes on from where it stopped. The plan is kept in the user's cache directory (`chunky/plans`) until the new firmware answers. Without that plan the command reads from the device what its flash holds, and sends the rest.

A device without a valid firmware does not tell which product it is. Unless an interrupted update of the same firmware was kept, give `--product`, and `--fw-version` when the version matters.

## Over CAN

`ww --can BUS:NODE dfu flash FILE` and `ww --can BUS:NODE chunky flash FILE` update a node of a CAN bus, for example `ww --can can0:16 dfu flash fw.elf`. The command reads the unique id of the node before the reset and finds the device by it afterwards, because its node id may differ in the bootloader. When no other host on the bus hands out node ids, the command does so while it runs.
