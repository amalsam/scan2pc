# scan2pc

Send photos, videos and files between an iPhone and a Windows PC over your own Wi-Fi.
Scan a QR code, pick files, done. There is nothing to install on the phone.

- **No cloud and no account.** Files go straight from the phone to the PC.
- **Both ways.** Send from the phone to the PC, or from the PC to the phone.
- **You decide.** Nothing is saved until you press Accept on the PC.
- **Survives interruptions.** If the connection drops, the transfer continues where it stopped.
- **One small program**, written in Rust.

## Use it

1. Download `scan2pc.exe` from [Releases](https://github.com/amalsam/scan2pc/releases), or [build it yourself](#build-it).
2. Start it. When Windows Firewall asks, allow it on **private networks**.
3. Connect the PC and the phone to the same Wi-Fi, or connect the PC to the phone's hotspot.
4. Scan the QR code with the iPhone's camera, open the link, and choose files.
5. Press **Accept** on the PC. Files are saved in `Downloads\scan2pc`, which you can change.

Keep the page open and the screen on while sending, because Safari pauses pages in the background. When you return to the page, it carries on.

### Send files to the phone

1. Scan the QR code first, and keep the page open on the phone.
2. On the PC, click **Send files to iPhone**, or drop files on the window.
3. On the phone, tap **Save** next to each file. Safari puts them in the Files app, under Downloads.

To add a picture to Photos, tap **View**, then touch and hold the picture. Folders can't be sent, so zip them first.

### The phone can't connect?

- Browsers other than Safari need permission: **Settings > Privacy & Security > Local Network** on the iPhone.
- If the PC has several networks (VPN, WSL, virtual machines), choose your Wi-Fi in the list under the QR code.
- Check that the Wi-Fi is set to *Private network* in Windows, or allow scan2pc on public networks too.
- Guest, hotel and office Wi-Fi often stops devices from reaching each other. Use the phone's hotspot instead.

## Security

- The QR code holds a random one-time code. It works for one phone, and changes after 10 minutes.
- **Transfers are not encrypted.** They use plain HTTP and WebSocket, because Safari does not accept a certificate for a local address without a warning. Someone on the same Wi-Fi could read what you send, so use a network that you trust.
- Files that you send to the phone have random links that only the paired phone is told. **Take back** and **Clear** remove them.
- File names from the phone are cleaned, existing files are never replaced, and unfinished files are deleted.

## Build it

Install [Rust](https://rustup.rs) 1.95 or newer, then:

```sh
cargo run              # try it
cargo test             # run the tests
cargo build --release  # target/release/scan2pc.exe
```

## How it works

| File | Job |
|---|---|
| `src/ui.rs` | Desktop window ([egui](https://github.com/emilk/egui)) |
| `src/link.rs` | Serves the phone page, and one WebSocket per phone ([axum](https://github.com/tokio-rs/axum)) |
| `src/download.rs` | Downloads from the PC to the phone |
| `src/protocol.rs` | Messages between the page and the PC |
| `src/hub.rs` | Pairing, sessions and transfer state |
| `src/storage.rs` | Safe names, partial files and saving |
| `assets/` | The page that opens on the phone, built into the program |

## Ideas for later

- A "Send to PC" shortcut in the iPhone's Share menu
- Encryption without certificate warnings
- Tray icon and start with Windows
- Saving many files to the phone with one tap

## License

[MIT](LICENSE)
