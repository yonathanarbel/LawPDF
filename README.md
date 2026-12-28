# LawPDF

**“The world's best PDF app for lawyers and law professors.”**  
That's the ambition behind LawPDF: a reader built around how legal scholars actually work.

Created by **Professor Yonathan Arbel**, LawPDF is a free, open-source desktop PDF
reader and annotation editor for Windows, Apple-silicon Macs, and Linux x86_64.

The [Microsoft Store edition for Windows](https://apps.microsoft.com/detail/9MZXSP0C423F)
adds Hebrew search, offline Hebrew and English OCR, and linked scrolling for
two scans in [version 0.2.98](docs/releases/v0.2.98.md).

[מדריך בעברית לחיפוש ולהשוואת סריקות](docs/HEBREW.md)

The direct downloads are at [version 0.2.97](docs/releases/v0.2.97.md), which
uses less memory to render pages. See [Linux setup](docs/LINUX.md) and
[Windows printing](docs/PRINTING.md).

Read the article, follow the footnotes, and keep your place. **Review Mode**
reconstructs reading flow and footnotes in law review articles, while the original
PDF remains available for checking quotations, citations, tables, and layout.
Highlight a passage for class, leave a comment on a colleague's draft, or work
through a case with search, annotation, and recovery tools in one application.

Review Mode provides a clear choice between **Show footnotes** and **Show
comments**, displaying one set in the margin at a time. Imported PDF comments
retain their authors and reply threads. Set your own comment name under **⋯ → Comment name…**, or
click your name on a comment to edit it globally. Author colors distinguish
readers. Narration uses **System**, **ElevenLabs**, or **OpenRouter** throughout
the app; select the source and configure provider keys in Settings.

Footnotes also offer **Find source**. Existing URLs and DOIs open directly;
otherwise BBGPT returns candidate article links in the note, with Crossref as a
fallback when BBGPT is unavailable. Choose **Find
article links** in Review to queue up to 32 unresolved footnotes at a time.
Lookups run in the background, deduplicate identical queries, and cache results.
Only the selected footnote text is sent; opening a document starts no searches.
Choose the matching result to make that note's button open the source during
the reading session. Search results are suggestions, not verified matches.

The “world's best” line expresses the creator's vision, not an independently
tested ranking. **LawPDF is a public beta.**

**Using a direct download of 0.2.92 or earlier?** Install 0.2.97 manually once.
The direct Windows and Mac editions of 0.2.94 through 0.2.96 can use the built-in updater.
Linux updates remain manual. See the [signing key transition](docs/CODE_SIGNING.md#identity-transition-in-0294).

## Download

[**Windows Store 0.2.98**](https://apps.microsoft.com/detail/9MZXSP0C423F) · [**Direct downloads for Windows, Mac and Linux 0.2.97**](https://github.com/yonathanarbel/LawPDF/releases/tag/v0.2.97)

| Platform | Download | Requirements |
| --- | --- | --- |
| Windows Store | [Microsoft Store](https://apps.microsoft.com/detail/9MZXSP0C423F) | Windows 10 build 19041 or later, x64. Microsoft signs the package and manages updates. |
| Windows installer | [LawPDFSetup-x64.exe](https://github.com/yonathanarbel/LawPDF/releases/download/v0.2.97/LawPDFSetup-x64.exe) | For 64-bit Windows. Installation may require administrator approval. |
| Windows portable | [LawPDF-windows-portable-x64.zip](https://github.com/yonathanarbel/LawPDF/releases/download/v0.2.97/LawPDF-windows-portable-x64.zip) | Extract the entire ZIP, then run `lawpdf.exe` |
| Mac | [LawPDF-macos.zip](https://github.com/yonathanarbel/LawPDF/releases/download/v0.2.97/LawPDF-macos.zip) | Requires an Apple silicon Mac (M-series) with macOS 13 or later. |
| Linux | [LawPDF-linux-x86_64.tar.gz](https://github.com/yonathanarbel/LawPDF/releases/download/v0.2.97/LawPDF-linux-x86_64.tar.gz) | For x86_64 Ubuntu 24.04 or a compatible modern glibc desktop. See [Linux setup](docs/LINUX.md). |

Close older LawPDF versions before installing or opening the new version.
Keep a backup of important PDFs while trying the beta.

### Windows installation

In the Store edition, open **More** (⋯) to check the app version. The
[0.2.98 update](docs/releases/v0.2.98.md) replaces the earlier 0.2.42 Store
edition. If you still see the older version, [check for updates in Microsoft
Store](https://support.microsoft.com/en-us/accounts-billing/get-updates-for-apps-and-games-in-microsoft-store)
and reopen LawPDF.

For direct downloads, run the installer or choose the portable ZIP.
These direct-download packages are not publisher-signed, so Windows may show an unknown-publisher
or reputation warning. Download only from this repository's release page.
The installer registers LawPDF as a PDF-capable app and offers the Windows
default-app chooser. You can also choose **Make LawPDF the default PDF
reader** from the **⋯** menu; Windows requires you to confirm the PDF
association yourself.

### Mac installation

Extract the ZIP and drag `LawPDF.app` to Applications. This build is ad hoc signed
and is **not notarized by Apple**. If macOS blocks the first launch, use Apple's
documented per-app approval process in **System Settings → Privacy & Security**
after attempting to open it. Do not disable Gatekeeper globally.
See [Apple's instructions](https://support.apple.com/en-us/102445) and our
[signing policy](docs/CODE_SIGNING.md).

### Linux installation

Verify the download against the release's `SHA256SUMS.txt`, extract the archive,
and run `./lawpdf`. Keep the extracted directory together. Optional `./install.sh`
adds LawPDF to your application menu without administrator rights; the in-app
menu can make it the default PDF reader. Updates are manual: extract a new
release into a new directory and run its installer script.

Printing needs a CUPS client, local OCR needs Tesseract, and System speech needs
`espeak-ng` or `espeak`. API speech playback needs `ffplay` or `mpg123`; MP3 export
works without either player. API credentials use an unlocked Secret Service
keyring. See [Linux setup](docs/LINUX.md) for details.

## Built for legal reading, research, and teaching

- **Read footnote-heavy scholarship:** Review Mode reconstructs reading flow
  and sets each footnote in the margin beside the line that cites it. Long or
  crowded notes are shortened to the room they have; click a note, or its
  number in the text, to read it in full. Keep the source PDF close for
  verification.
- **Follow the page into Review Mode:** a brief reveal shows its words moving
  into the reading column and footnote cards on the first switch. Review Mode
  opens at your current page. Reduced motion skips the animation, and any
  click, scroll, or key press ends it.
- **Know what you are reading:** the masthead names the article, its authors,
  and its citation, read from the PDF itself, with contents, find, and the
  Original / Review / Side by side switch beneath.
- **Prepare for class and workshops:** highlight, underline, comment, add text
  boxes, and save annotated PDFs. The markup tools, zoom, page, and save status
  share one bar you can drag anywhere over the page.
- **Read a colleague's feedback:** switch the Review margin to comments to see
  existing PDF comments, their authors, and reply threads beside the reflowed
  article. Your own comment name is configurable, and each author has a
  consistent color.
- **Find a footnote's source:** open an existing URL or DOI, or request candidate
  article links from the footnote. Choose the matching result yourself; batches
  are limited to 32 unresolved notes and run in the background.
- **Choose your narration:** System speech keeps the text local. ElevenLabs and
  OpenRouter support API narration and MP3 export with your own keys; provider
  charges apply. You can include footnotes after the body.
- **Print on Windows, Mac, or Linux:** Windows **Ctrl+P** or the visible
  **Print…** button opens a live preview with page ranges, copies, duplex,
  paper size, scaling, margins, 1/2/4 pages per sheet, grayscale, and annotation
  controls. See [Windows printing](docs/PRINTING.md). Mac uses **Command-P / File → Print…**
  dialog, including Save as PDF. Linux uses **Ctrl+P** with CUPS printer, copy,
  and page-range controls. Both print a separate copy containing current,
  including unsaved, annotations. A Linux queue receipt confirms acceptance by
  CUPS, rather than paper output.
- **Find a passage** with Ctrl+F or Command+F. The [0.2.98 Store update](docs/releases/v0.2.98.md)
  adds Hebrew search with or without vowel marks, including mixed-language citations.
- **Compare scans** in 0.2.98 by opening both PDFs and choosing **Side by side**.
  Click a pane to search or zoom it. Line up the pages and choose **Link scrolling**
  to keep them together, even when one PDF has extra cover pages.
- **Read scanned materials** with local OCR. Windows and macOS can use their
  built-in recognizers. Linux uses Tesseract. Windows 0.2.98 adds a bundled
  offline fallback and **Hebrew + English OCR** under **More**. In a comparison,
  choose **Local OCR** to read one or both PDFs. **OCR: save a searchable copy**
  writes a separate PDF. **Cloud OCR** through OpenRouter is optional.
- **Keep your work:** automatic annotation saving, visible save status,
  undo/redo, recovery copies, and external-file conflict detection. Closing
  waits for pending writes; failed writes keep the document open.
  Protected PDFs require Save As for an annotated copy.
- **Choose where to save:** use **Save As…** in the toolbar or the Mac **File**
  menu (⌘⇧S on Mac, Ctrl+Shift+S on Windows and Linux). Choose a folder and filename;
  further edits save to that file. **File → Show in Finder** locates the current
  PDF on Mac, and hovering over the save status shows its full path.
  **Export → Save PDF copy** makes a separate copy while keeping the current
  document open at its original location.
- **Choose your tools:** optional AI-provider features, with provider keys stored
  in the operating system's credential store. Review the
  [privacy guide](docs/PRIVACY.md) before using network-backed features.

## What to expect from this beta

In the 0.2.97 four-PDF test on an Apple M1, median page preparation time fell 22–26%
at two high-resolution settings. Steady scrolling changed little. Performance
varies with the PDF and your hardware.
OCR may still miss superscripts in scans. Check quotations and citations against
the original PDF. The [Store verification record](docs/MICROSOFT_STORE.md)
includes public package details and installed OCR tests. For direct downloads,
publication verifies package checksums, GitHub
build provenance, the signed update manifest, and exact Windows installation
evidence. See the [release verification](docs/releases/v0.2.97.md) and downloadable
[artifact record](https://github.com/yonathanarbel/LawPDF/releases/download/v0.2.97/RELEASE-VERIFICATION.json).
Hosted Windows installation checks do not establish testing on the maintainer's
own Windows hardware.

Broader screen-reader workflows, real-world reliability, large-document
performance, and signed-update replacement/recovery still need more testing.
Reading reconstruction can make mistakes: verify quotations and citations
against the original PDF, and keep backups of important work.

Direct Windows and Mac updates require a manifest signed by LawPDF's pinned
release key plus matching package sizes and SHA-256 hashes. Linux updates use
the manual download route, with package checksums and GitHub build provenance. This is separate from Windows publisher
signing and Apple notarization. Until the complete automatic-update path is
qualified, the release-page downloads provide the manual installation route.

Found a problem? [Report an issue](https://github.com/yonathanarbel/LawPDF/issues).
Include your operating system, LawPDF version, and steps to reproduce it.
Do not post confidential client files or private research.

## Creator, license, and no warranty

### A little coffee, a lot of gratitude

LawPDF is free. If you enjoy using it and want to support my coffee addiction,
you can [buy me a coffee](https://buymeacoffee.com/lawpdf). A little coffee keeps
the footnotes flowing. Support is entirely optional and does not unlock features.
The small coffee cup in the app's top bar opens the same support page in your browser.

### License

**Created and maintained by Professor Yonathan Arbel.**

LawPDF is free and open source under the [MIT License](LICENSE).
**It is provided “AS IS,” without warranty of any kind, express or implied,
including merchantability, fitness for a particular purpose, and
noninfringement.** The license also limits the authors' liability.
No promise of error-free operation, document preservation, or suitability for a
particular legal matter is made. See the full license for its terms.

The Linux and imported-comment foundations adapt Sarah Lawsky's MIT-licensed
LawPDF fork; see [Contributors](CONTRIBUTORS.md). Bundled third-party components
and models are credited in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
Technical evidence and remaining qualification work are documented in
[the Store verification record](docs/MICROSOFT_STORE.md),
[the direct release evidence](docs/releases/v0.2.97.md)
and [release procedure](docs/RELEASING.md).
