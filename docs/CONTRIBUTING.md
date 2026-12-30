# Contributing

## Setup

Run `tools/dev-setup.sh` once in every clone. It turns on the commit checks and
sets a neutral commit identity.

Before committing: `cargo fmt`, `cargo clippy --all-targets`, `cargo test`.

## Privacy

This repository is public. Never commit:

- recordings, photos, screenshots, or anything made from them
- calibration, serial numbers or location data from a real camera
- names, email addresses, account names, or paths from your computer

`tools/privacy-check.sh` catches the common cases, but it can't judge content.
Tests use synthetic images and made-up calibration values. Keep real recordings
outside the clone.

## Clean-room rules

FusionStitch is based on file formats, published documentation and methods, and
observed output. Don't copy or decompile code, shaders or lookup tables from
GoPro's software. Other projects can be a source of facts; copy code only if its
licence is compatible with GPL-3.0, and credit it.
