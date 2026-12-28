# Third-Party Notices

This file summarizes third-party software distributed with LawPDF or linked into
the desktop release builds. It is a practical notice file, not legal advice.

## Rust Dependencies

Each desktop package contains a target-specific `THIRD_PARTY_RUST_LICENSES.csv`
and a `rust-licenses/` directory copied from the locked upstream crates by
`tools/package_rust_notices.py`. The inventory uses `cargo metadata --locked`
with the package's target platform. The repository's older Windows inventory
is retained as historical reference; packaging regenerates it after dependency
changes.

Some upstream crate archives omit their workspace license files. Matching
upstream notices are vendored in `third_party/rust-extra/` with pinned source
revisions and SHA-256 hashes. Packaging includes those notices and their
provenance, and fails if a required crate has no license text.
For four older crates without an upstream license file, the supplement includes
the upstream license declaration/author metadata and the unmodified standard
SPDX license text; the provenance identifies this explicitly.

## PDFium Binaries

Mac, Windows, and Linux x86_64 builds bundle the matching `chromium/8057` release from
[bblanchon/pdfium-binaries](https://github.com/bblanchon/pdfium-binaries/releases/tag/chromium/8057),
published September 14, 2026. Downloaded archives are checked against the
publisher's SHA-256 digests. The exact library hashes are recorded in
`release-manifest.json` and checked before packaging. The upstream license files
and dependency notices are distributed under `third_party/pdfium-binaries/`
(Windows), `third_party/pdfium-binaries-mac-arm64/` (Mac), and
`third_party/pdfium-binaries-linux-x64/` (Linux). Linux acquisition is pinned by
`scripts/fetch-pdfium-linux.sh`, including both archive and shared-library hashes.

## EB Garamond

LawPDF bundles EB Garamond for the user interface. EB Garamond is licensed under
the SIL Open Font License 1.1. The OFL text is committed under:

```text
third_party/eb-garamond/OFL.txt
```

## Frank Ruhl Libre

The masthead title is set in Frank Ruhl Libre Black, Copyright 2015 The Frank
Ruhl Libre Project Authors, licensed under the SIL Open Font License 1.1. LawPDF
embeds a static Black instance subset to Latin characters
(`vendor/fonts/FrankRuhlLibre-Black.ttf`), made from the variable font published
in [google/fonts](https://github.com/google/fonts/tree/main/ofl/frankruhllibre).
LawPDF also embeds the Regular (weight 400) instance with Hebrew glyphs
(`vendor/fonts/FrankRuhlLibre-Regular.ttf`) for the interface and searchable
copies, from [the same family](https://github.com/google/fonts/tree/d02656ab69a1e0e58a41973c6930ec2c306a34c2/ofl/frankruhllibre).
The family declares no Reserved Font Name, so the instanced subset keeps its
name. The OFL text is committed under:

```text
third_party/frank-ruhl-libre/OFL.txt
```

## Inno Setup

The Windows installer is built with Inno Setup and includes the Inno Setup setup
runtime. Its license is committed under:

```text
third_party/inno-setup/LICENSE.txt
```

## OCR engines

On-device OCR uses the recognizer included with the operating system:
`Windows.Media.Ocr` on Windows and the Vision framework on macOS. Neither is
bundled or redistributed by LawPDF. Windows packages include a local fallback built from
[Tesseract](https://github.com/tesseract-ocr/tesseract) and
[Leptonica](https://github.com/DanBloomberg/leptonica) with the pinned
Microsoft vcpkg ports in `scripts/build-windows-ocr.ps1`. Their copyright and
license files, including those of linked dependencies, ship in `ocr/licenses`.
The English and Hebrew [tessdata_fast](https://github.com/tesseract-ocr/tessdata_fast)
models are distributed under Apache 2.0 with their license in `ocr/tessdata`.
Other desktop builds can use a separately installed Tesseract.

## CatBoost Model Evaluation Library

Review Mode bundles the CatBoost model evaluation library and a trained CBM
model. CatBoost is Copyright 2017–2026 YANDEX LLC and is distributed under the
Apache License 2.0. Release libraries are pinned to CatBoost 1.2.10 artifacts
published by the official `catboost/catboost` GitHub project. The Windows DLL
and Linux shared library are checksum-verified by
`scripts/fetch-catboost-windows.ps1` and `scripts/fetch-catboost-linux.sh` before
packaging.

The Apache License 2.0 text is committed at:

```text
third_party/catboost/LICENSE
```

## Linux contribution

Linux desktop integration, CUPS printing, and the original Linux packaging
foundation are adapted from Sarah Lawsky's LawPDF Linux port, shared under
LawPDF's MIT license with permission to reuse. Her contribution is credited in
`CONTRIBUTORS.md`.
