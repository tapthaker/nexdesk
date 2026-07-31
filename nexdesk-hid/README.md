# Nexdesk HID Switch

`nexdesk-hid` is a local, low-latency keyboard and trackpad switch. It exclusively captures the SliceMK and transparently proxies native Apple Magic Trackpad 2 reports to one of two connected computers.

## Controls

- Command/Super+`[` selects the left computer (Omarchy).
- Command/Super+`]` selects the right computer (MacBook Air).

The keyboard and trackpad always switch together.

The bracket press is consumed. Switching releases every key on the old destination, clears held-key state, and initializes the new destination with an all-keys-released report. Any key held during a switch must be released and pressed again.

Both outbound HID connections stay open, so switching does not wait for Bluetooth reconnection. Keyboard reports never travel over the network.

## Active hardware

- Router: `tapan-linux-ci`
- Bluetooth adapter: TP-Link UB500 `6C:4C:BC:B5:44:FE`
- Input keyboard: SliceMK `CB:2C:0C:C4:DD:35`
- Input trackpad: Apple Magic Trackpad 2 A1535 `00:81:2A:90:96:9A`
- Left host: Omarchy `E8:BF:B8:59:59:06`
- Right host: MacBook Air `68:5E:DD:55:7F:56`

## Deploy

Install native build dependencies once:

```bash
sudo apt-get install -y build-essential pkg-config rsync
```

Build on `tapan-linux-ci`, install the checksum-verified binary, and install the service:

```bash
cd nexdesk-hid
scripts/deploy-linux-ci.sh
scripts/install-linux-ci-service.sh
```

The service starts with the left host selected:

```bash
ssh tapan-linux-ci 'sudo systemctl status nexdesk-hid.service'
ssh -t tapan-linux-ci 'sudo journalctl -fu nexdesk-hid.service'
```

The service selects the Bluetooth adapter by permanent address, because Linux may change its `hciN` name after reboot.

## Pairing

The persistent service keeps discovery and new pairing disabled. Open a bounded three-minute pairing window only when adding a host:

```bash
scripts/open-hid-pairing.sh
```

Override the duration with `NEXDESK_HID_PAIRING_SECONDS`. The pairing server advertises `Nexdesk Keyboard` and remains active after discovery closes; the persistent switch resumes on reboot.

BlueZ's Classic `input` plugin normally owns the HID control and interrupt PSMs. `systemd/bluetooth-nexdesk-hid.conf` disables only that plugin. BlueZ BLE HOG support remains enabled to receive the SliceMK.

## Commands

Run the switch directly:

```bash
sudo /usr/local/bin/nexdesk-hid route \
  --adapter 6C:4C:BC:B5:44:FE \
  --trackpad 00:81:2A:90:96:9A \
  --left-host E8:BF:B8:59:59:06 \
  --right-host 68:5E:DD:55:7F:56 \
  --selected left
```

Monitor SliceMK events without grabbing it:

```bash
sudo /usr/local/bin/nexdesk-hid input-monitor --hid-reports
```

Event device numbers are unstable across Bluetooth reconnections. The switch therefore discovers the exact input name `SliceMK ErgoDox Keyboard` unless `--device` is supplied explicitly.
