# SecureWipe

[![CI](https://github.com/heyitsgautham/erase-sure/actions/workflows/ci.yml/badge.svg)](https://github.com/heyitsgautham/erase-sure/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-yellow.svg)](./LICENSE)
[![Rust 1.82+](https://img.shields.io/badge/Rust-1.82%2B-orange)](https://www.rust-lang.org/)

SecureWipe erases Linux drives with NIST SP 800-88 Rev.1 methods and writes a signed certificate of what it did.
Anyone holding the public key can check that certificate later, offline with the CLI or in the web portal.

It is for people who hand on or recycle old drives and need a record that each one was wiped.
It started at Smart India Hackathon 2025, as an answer to problem statement 25070 from JNARDDC, Ministry of Mines.

[Quick start](#quick-start) | [Architecture](#architecture) | [CLI reference](#cli-reference) | [Portal API](#verification-portal-api) | [Known limits](#known-limits) | [Contributing](#contributing)

## What it does

- **Finds drives.** Lists model, serial, size and bus, and marks each drive CRITICAL, HIGH or SAFE by what is mounted on it.
- **Backs up first.** Encrypts chosen folders with AES-256-CTR, writes a SHA-256 manifest and re-reads a random sample.
- **Plans before it wipes.** The default run prints the plan and touches nothing. See the [safety model](#safety-model).
- **Wipes and checks.** Reads random sectors before the wipe, runs CLEAR or PURGE, then proves those sectors are gone.
- **Signs the result.** Writes JSON and PDF certificates signed with Ed25519, and links a wipe to its backup certificate.
- **Verifies.** The FastAPI portal checks a certificate's schema, signature, hash and backup link.

There is a Tauri desktop app on top of the CLI for the same steps.

## Known limits

- The drive's own erase commands are tested with the real nvme-cli and hdparm against [emulated drives](tests/emulated-drive/run.sh), not yet on a physical one.
- PURGE falls back to one random overwrite when the drive has no usable erase command, sits behind USB, has several NVMe namespaces, or its ATA security is frozen by the firmware.
  An overwrite cannot reach the spare blocks an SSD keeps for itself, so do not rely on it for an SSD that held sensitive data.
  The plan says which method will run. The certificate names the one that did, and certifies an overwrite as CLEAR even when you asked for PURGE.
- Verification checks up to 128 sectors that the host can read. It catches a drive that erased nothing, but it can miss a small leftover area and cannot see spare blocks.
- Wiping works on Linux only.

---

## Architecture

SecureWipe is a Linux disk sanitization tool with three parts in one repository.

| Part | Folder | Language | What it does |
|---|---|---|---|
| Core engine and CLI | `core/` | Rust | Discovers drives, plans and runs CLEAR and PURGE wipes, makes encrypted backups, writes and signs JSON and PDF certificates |
| Desktop UI | `ui/` | Tauri 1 + React 18 + TypeScript | Spawns the `securewipe` binary and streams its output into a guided workflow |
| Verification portal | `portal/` | Python + FastAPI | Checks a certificate against its JSON schema and its Ed25519 signature |

```
          +---------------------+        spawns, streams stdout/stderr
          |  ui/ (Tauri, React) | ------------------------------------+
          +---------------------+                                     |
                                                                      v
+---------------------------+    lsblk, hdparm, nvme,    +----------------------+
| Linux block devices       | <------ dd, smartctl ----- | core/ securewipe CLI |
+---------------------------+                            +----------------------+
                                                                      |
                                     signed JSON + PDF certificates   |
                                     in ~/SecureWipe/certificates     v
                                                         +----------------------+
                                                         | portal/ FastAPI      |
                                                         | POST /verify         |
                                                         +----------------------+
```

### Core modules

| File | Responsibility |
|---|---|
| `core/src/main.rs`, `cmd/` | clap CLI, one module per subcommand (`discover`, `backup`, `wipe`, `cert/`) |
| `core/src/device.rs` | Parses `lsblk -J`, enriches with `smartctl`, `hdparm` and `nvme`, and classifies each drive as CRITICAL, HIGH or SAFE |
| `core/src/wipe.rs`, `wipe/` | The `NistAlignedWipe` engine, with `plan.rs` for dry runs, `runner.rs` for the `CommandRunner` every external command goes through, and `verify.rs` for sector sampling |
| `core/src/backup.rs`, `backup/` | AES-256-CTR encrypted backup with a SHA-256 manifest and sampled verification (`files.rs`), and its certificate (`certificate.rs`) |
| `core/src/cert.rs`, `schema.rs` | Builds schema-shaped certificates and validates them against `certs/schemas/*.json` |
| `core/src/signer.rs` | RFC 8785 style canonical JSON and Ed25519 signing and verification |
| `core/src/pdf.rs`, `pdf/`, `cert_pdf.rs`, `core/python/` | PDF certificates, from printpdf or from the ReportLab scripts in `core/python/` |
| `core/src/logging.rs` | `tracing` subscriber that writes one JSON object per line to stderr, filtered by `SECUREWIPE_LOG` |

### Safety model

The CLI plans by default and only writes to a device when every guard passes.

1. `securewipe wipe --device X` without `--danger-allow-wipe` prints a plan and touches nothing.
2. With `--danger-allow-wipe`, the environment must also hold `SECUREWIPE_DANGER=1`.
3. A drive classified CRITICAL (one of its partitions is mounted at `/`) is blocked unless `--iso-mode` says you booted from the SecureWipe ISO.
4. The operator types `WIPE <serial>` (or `CONFIRM WIPE` when the serial is unknown), or passes the same text in `SECUREWIPE_CONFIRM_TOKEN`.
5. The engine unmounts the device's partitions and stops if anything still holds the drive.
   PURGE then uses the strongest erase command the drive reports, in the order below, waits for it to finish, and reads the sampled sectors again.
   A single sample that kept its data fails the wipe, and no certificate is written.
   CLEAR always overwrites with zeros.
6. If an erase was started and the drive does not say how it ended, the wipe stops with an error instead of overwriting.

| Drive | PURGE commands, first supported one wins |
|---|---|
| NVMe | sanitize block erase, sanitize crypto erase |
| SATA | sanitize block erase, sanitize crypto scramble, enhanced security erase |
| Anything else, or none of these | HPA/DCO reset, then one random overwrite |

The enhanced security erase sets a temporary ATA password, `securewipe`, which the drive drops when it finishes.
If power fails halfway, unlock the drive with `hdparm --user-master u --security-disable securewipe /dev/sdX`.

Tests never reach a real device.
Wipe tests run against temp files through a fake `CommandRunner`, CI refuses to run as root, and the published Docker images run unprivileged with no block devices mapped in.
The emulated drive test runs as root in its own container, which may only open loop devices.

---

## Quick start

### With Docker

```bash
git clone https://github.com/heyitsgautham/erase-sure.git
cd erase-sure
docker compose up --build
curl http://localhost:8000/health
```

`docker compose up` builds the portal image, writes a development key pair into the `keys` volume on first start, and serves the portal on port 8000.
Set `PORTAL_PORT` to use another port.
The CLI image runs on demand.

```bash
docker compose run --rm cli cert validate --file /data/latest_cert.json
```

The CLI container is unprivileged and sees no block devices, so it cannot wipe.

### From source

Prerequisites are Rust 1.82 or newer, Python 3.11 or newer, Node.js 20, and on Linux `util-linux`, `hdparm`, `nvme-cli` and `smartmontools` for real drives.

Build and test the core.

```bash
cd core
cargo build --release
cargo test
./target/release/securewipe discover --format human   # read-only
```

One core test renders a PDF through `python3`, so install the portal packages first (next step) or that test fails with a missing `reportlab`.

Set up the portal.

```bash
cd portal
python3 -m venv .venv && source .venv/bin/activate
pip install --require-hashes -r requirements-lock.txt
python keygen.py                 # writes ../keys/dev_private.pem and ../keys/dev_public.pem once
python run.py                    # http://localhost:8000
```

Run the desktop UI.

```bash
cd ui
npm ci
npm run tauri dev                # needs the core binary in core/target/debug or core/target/release
```

`npm run dev` serves the React app alone on http://localhost:1420, but every action calls the Tauri backend.
Wiping from the UI needs root, see `run-gui-sudo.sh` and `SUDO_REQUIREMENTS.md`.

---

## Configuration

Copy `.env.example` to `.env` in the folder you run the CLI from, because `securewipe` loads `.env` from its working directory.
The portal reads its variable from the process environment.

| Variable | Read by | Purpose |
|---|---|---|
| `SECUREWIPE_SIGN_KEY_PATH` | CLI | Ed25519 PKCS#8 PEM used when `--sign` is set and `--sign-key-path` is not |
| `SECUREWIPE_PUBKEY_PATH` | portal | Trusted Ed25519 public key, default `keys/dev_public.pem` |
| `SECUREWIPE_DANGER` | CLI | Must be `1` for `--danger-allow-wipe` to proceed |
| `SECUREWIPE_CONFIRM_TOKEN` | CLI | Non-interactive confirmation, `WIPE <serial>` or `CONFIRM WIPE` |
| `SECUREWIPE_LOG` | CLI | Log filter in `tracing` EnvFilter syntax, default `info`, for example `securewipe::wipe=debug` |
| `PORTAL_PORT` | docker compose | Host port for the portal, default 8000 |

Keys live in `keys/`, which git ignores.
Never commit a private key.

---

## CLI reference

`cert verify` and `cert validate` exit non-zero for a certificate that should not be trusted.
Every command prints its result as JSON on stdout and its logs as JSON lines on stderr, so `2>/dev/null` leaves output a script can parse.

```bash
# Discover drives with risk levels (read-only)
securewipe discover --format human

# Encrypted backup of chosen folders to a destination
securewipe backup --device /dev/sdb --dest /media/usb --paths ~/Documents --paths ~/Pictures --sign

# Plan a wipe (safe, prints the plan only, and refuses --sign because there is no wipe to certify)
securewipe wipe --device /dev/sdb --policy PURGE --format human

# Destructive wipe, as root, after a typed confirmation
sudo SECUREWIPE_DANGER=1 securewipe wipe --device /dev/sdb --policy CLEAR \
  --danger-allow-wipe --sign --backup-cert-id <backup-cert-id>

# Certificates in ~/SecureWipe/certificates
securewipe cert --show <cert-id>
securewipe cert --export-pdf <cert-id>
securewipe cert sign --file cert.json --key keys/dev_private.pem
securewipe cert verify --file cert.json --pubkey keys/dev_public.pem
securewipe cert validate --file cert.json
```

`--policy` takes `CLEAR` (one zero pass) or `PURGE` (controller sanitize, or an HPA/DCO reset and one random pass).
`--samples` sets how many sectors the planner reports for verification.

---

## Verification portal API

| Method | Path | Description |
|---|---|---|
| `GET` | `/` | HTML page with usage notes |
| `GET` | `/health` | `status`, `schemas_loaded`, `public_key_loaded`, `version` |
| `POST` | `/verify` | Validate one certificate; add `linked_backup_cert` to a wipe certificate to check the chain |
| `GET` | `/verify/{cert_id}` | Placeholder that points to `POST /verify` |

```bash
curl -X POST http://localhost:8000/verify \
  -H "Content-Type: application/json" \
  -d @tests/test_backup_cert.json
```

The response holds `schema_valid`, `signature_valid`, `hash_valid`, `chain_valid`, a `cert_summary`, the `computed` SHA-256 of the body and a list of `errors`.
A body that is not a JSON object gets a 400.

---

## Testing

| Part | Command | Notes |
|---|---|---|
| core | `cd core && cargo test` | unit tests in `src/<module>/tests.rs`, CLI tests in `tests/`; the PDF test needs `python3` with the portal packages |
| core lint | `cargo fmt --check && cargo clippy --all-targets -- -D warnings` | |
| core coverage | `cargo llvm-cov --all-targets --summary-only --fail-under-lines 70` | needs `cargo-llvm-cov` |
| PURGE | `tests/emulated-drive/run.sh` | needs Docker; the container may only open loop devices |
| portal | `cd portal && python -m pytest --cov` | fails under 80% coverage |
| portal lint | `ruff check . && ruff format --check .` | config in `portal/pyproject.toml` |
| certificate schemas | `cd portal && python -m pytest ../tests/test_backup_schema.py ../tests/test_wipe_schema.py` | valid, broken and tampered certificates against `certs/schemas/` |
| ui lint | `cd ui && npm ci && npm run lint && npm run format:check && npm run typecheck` | ESLint 9 with zero warnings, Prettier, strict `tsc` |
| ui tests | `npm run test:coverage` | Vitest on jsdom with a fake Tauri backend; fails under 90% of lines |
| ui build | `npm run build` | `tsc`, then the Vite bundle |
| desktop backend | `cd ui/src-tauri && cargo test` | integration tests in `ui/src-tauri/tests/`; needs WebKitGTK 4.0 headers on Linux and a built `ui/dist` |

GitHub Actions runs all of these on every push and pull request, plus `cargo audit`, `pip-audit`, `npm audit`, a gitleaks scan and a Docker build with a health check.
See `.github/workflows/ci.yml`.

The shell scripts in `tests/` and `tests/scripts/` exercise a real Linux machine, and `test_destructive_wipe_integration.sh`, `test_hpa_dco_demo.sh` and `test_wipe_cli_unit.sh` call the destructive wipe path.
Read each one before running it, and never point one at a disk you care about.

---

## Project structure

```
erase-sure/
├── core/                  Rust engine and securewipe CLI
│   ├── src/               modules listed above, unit tests in src/<module>/tests.rs
│   ├── tests/             integration tests (CLI, signing, fake-runner wipes)
│   └── Dockerfile         CLI image
├── ui/                    Tauri + React desktop app
│   ├── src/               screens, components, hooks, lib, context; see ui/README.md
│   └── src-tauri/         Rust side of the Tauri app, rules in src/{args,cli,files,wipe}.rs
├── portal/                FastAPI verification portal
│   ├── app/               routes in main.py, checks in signature.py and verification.py
│   ├── keygen.py          development key pair helper
│   └── Dockerfile         portal image
├── certs/schemas/         backup and wipe certificate JSON schemas
├── tests/                 PDF generators, fixtures and Linux shell test scripts
├── docs/, instructions/   design notes, PRD and implementation write-ups
├── iso/                   bootable ISO notes
└── docker-compose.yml     portal plus on-demand CLI
```

---

## Standards

| Standard | What the code does |
|---|---|
| NIST SP 800-88 Rev.1 | CLEAR is one overwrite pass; PURGE tries controller sanitize, then falls back to an HPA/DCO reset and one random pass; both compare sampled sectors before and after; see [known limits](#known-limits) |
| Ed25519 (RFC 8032) | Certificate signatures, `ed25519-dalek` in the CLI and PyNaCl in the portal |
| JSON Schema Draft-07 | `certs/schemas/backup_schema.json` and `wipe_schema.json` |
| AES-256 (FIPS 197) | Backup encryption in CTR mode |

---

## Security

- Private keys are loaded at runtime from a path and are never committed; `keys/`, `*.pem` and `.env` are gitignored and kept out of Docker builds.
- CRITICAL drives are blocked unless `--iso-mode` is set, and every destructive run needs the flag, the environment variable and the typed confirmation.
- CI runs gitleaks over the full history and audits Rust, Python and npm dependencies on every push.

Report a vulnerability privately to the maintainers instead of opening a public issue.

---

## Contributing

See [CONTRIBUTING.md](./CONTRIBUTING.md) for setup, checks and commit style.

---

## License

MIT, see [LICENSE](./LICENSE).

---

## Disclaimer

This tool destroys data and the destruction cannot be undone.
Back up first, test on spare drives, check the device path twice, and wipe system drives from bootable media.
SecureWipe is not certified against NIST SP 800-88 or any other standard, and you remain responsible for meeting your own regulatory requirements.

---

## Roadmap

Done in the MVP:

- [x] CLEAR and PURGE wipes on Linux
- [x] AES-256-CTR encrypted backup
- [x] JSON and PDF certificates with Ed25519 signatures
- [x] FastAPI verification portal
- [x] Tauri desktop UI

Next:

- [ ] Try the drive erase commands on physical NVMe and SATA drives
- [ ] Windows support
- [ ] Batch workflows
- [ ] Certificate lookup by ID in the portal
