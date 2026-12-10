# Contributing to PrintBridge

Thank you for helping make **PrintBridge** work reliably with every USB printer!

---

## Adding a New Printer to `assets/quirks.json`

1. Plug the printer into your Linux host and inspect its USB descriptors:
   ```bash
   sudo printbridge scan --json
   ```
   Note the `vendor_id` (4-char lowercase hex), `product_id`, `manufacturer`, `product`, and `is_ipp_usb`.

2. Add an entry to [`assets/quirks.json`](assets/quirks.json):
   ```json
   {
     "id": "hp-laserjet-example",
     "vendor_id": "03f0",
     "product_id": "0000",
     "manufacturer": "HP",
     "model": "LaserJet Example",
     "match_patterns": ["LaserJet Example"],
     "driver_family": "foo2zjs",
     "apt_packages": ["printer-driver-foo2zjs", "printer-driver-foo2zjs-common"],
     "ppd_patterns": ["foo2zjs", "LaserJet_Example"],
     "preferred_backend": "usb",
     "avoid_backends": ["hp:/usb/"],
     "requires_firmware": false,
     "firmware_command": null,
     "fast_bbox_recommended": true,
     "notes": "Short note on firmware, Smart Install, or backend quirks."
   }
   ```

3. Validate the database and unit tests:
   ```bash
   cargo test
   ```

---

## Developing & Testing the Web UI Locally (macOS / Non-USB Hosts)

PrintBridge includes a built-in `--mock` mode so you can iterate on the React 19 + Tailwind CSS v4 dashboard without a Raspberry Pi or physical USB printer:

```bash
# Terminal 1: Vite dev server (hot-reloads React/CSS and proxies /api to :9100)
cd web && npm install && npm run dev

# Terminal 2: Rust backend simulating HP LaserJet M1005 MFP (03f0:3b17)
cargo run -- serve --mock --port 9100
```

Or test the single-binary production bundle directly:

```bash
cd web && npm run build && cd ..
cargo build --release
./target/release/printbridge serve --mock --port 9100
```

---

## Pull Request Checklist

- `cd web && npm run build` passes with zero TypeScript/Vite errors.
- `cargo test` passes all unit and API tests.
- `cargo clippy --all-targets -- -D warnings` passes with zero warnings.
- Never shell out with interpolated user strings—pass explicit argument arrays to `tokio::process::Command`.
