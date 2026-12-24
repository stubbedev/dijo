# 0.2.25 (2026-12-24)

### Fixed

* Light text on a dark or coloured region with a rounded or elliptical outline, such as a speech bubble, button or
  sticker, is read on a page that is otherwise dark on light. Only regions dark along all four edges of their box
  were inverted, and a mid-tone region was taken for shadow and whitened before it was looked for (#425).

### Changed

* Rust dependencies are updated (#428).

# 0.2.24 (2026-12-22)

### Changed

* The macOS archive is cross-compiled on Linux, and is no longer run on macOS before it is published. Its OCR library
  runs on macOS 11 and later, as the executable does; it was built for macOS 15.

# 0.2.23 (2026-12-19)

### Changed

* Rust dependencies are updated, among them `hayro` 0.10 with `hayro-jbig2` 0.5, `hayro-jpeg2000` 0.6 and
  `hayro-ccitt` 0.6, `rusqlite` 0.44, `walkdir` 3, `ureq` 3.6, `hyper` 1.13.1 and `jsonschema` 0.65 (#424).

# 0.2.22 (2026-12-12)

### Added

* `tesseract-ocr-parser` `outputType` `HOCR` is honoured on `/tika/config/html`: images and OCRed PDF pages are answered
  with tesseract's hOCR (`ocr_page`, `ocr_carea`, `ocr_par`, `ocr_line`, `ocrx_word` with `bbox` and `x_wconf`), boxes in
  the pixels of the image or of the page as rendered for OCR (#421, #423).

### Changed

* Every `tesseract-ocr-parser` setting is now applied (`language`, `outputType`), accepted and ignored by design (the
  settings that tune when and how OCR runs, such as `skipOcr` and `minFileSizeToOcr`), or refused with 400 naming it
  and the supported settings, instead of being dropped silently (#422).

### Security

* `serde`, `serde_core` and `serde_derive` 1.0.229, which were yanked, are replaced by 1.0.230.

# 0.2.21 (2026-12-07)

### Security

* `serde_json` is updated to 1.0.157, past RUSTSEC-2026-0649 (deserializing a `RawValue` from a `Map` skipped JSON
  validation) and RUSTSEC-2026-0650 (parsing a `Value` from untrusted input could overflow the stack).
* `pin-project-lite` 0.2.18, which was yanked, is replaced by 0.2.19.

### Changed

* Rust dependencies, including `sha2` 0.11.3 and the `rav1d` pin, the Nix flake inputs and the CI action pins are
  updated.

# 0.2.20 (2026-11-22)

### Fixed

* A worker stopped over `--worker-max-rss-bytes` or `--timeout` is answered with 413 or 504 even when it dies between
  writing its head and the server reading it; it could answer 200 with a cut or empty body instead (#410).

### Security

* `url` is updated to 2.5.9, past RUSTSEC-2026-0592.

# 0.2.19 (2026-11-21)

### Added

* The server answers every route of tika-server 4.2: the multipart `/config` and `/form` uploads of `/tika`, `/rmeta`,
  `/meta` and `/unpack`, among them `POST /tika/config/text` and `/tika/config/json/text`, which Kontainer extracts
  through. A config part's content handler and tesseract languages are applied, OCR and timeout tuning dijo decides
  itself is ignored, and any other component is refused with 400 (#394). Also XMP metadata (`application/rdf+xml`),
  `GET /`, `GET /status`, the preset routes and `PUT /unpack/all/{handler}`; handlers are named in any case, with
  `txt`, `markdown` and `body`.
* An extraction that dies answers tika-server's 503 `{"status":"TIMEOUT"}`, `"OOM"` or `"UNSPECIFIED_CRASH"` on
  tika-server's routes, which clients read the cause from.
* Epson, Kodak, Leaf, Olympus/OM System and Panasonic raw images are detected and read as Tika 4.2 reads them, as are
  Windows icons and cursors (#398). BigTIFF metadata (#400) and GeoTIFF keys with their EPSG descriptions (#401) are
  read as metadata-extractor 2.22 reads them.
* An embedded thumbnail is written in its package entry headed by its name, as Tika writes it; its content is still
  not parsed or OCRed.
* Old Word and PowerPoint documents carry `meta:line-count` and `meta:paragraph-count` (#404).

### Changed

* Tika 4.2.0 is the reference: `just conformance` and `just server-compare` use it, and no document of its corpus
  fails any more (1068 of 1117 work or are empty on both sides). `just mime-reference` re-records the detection
  reference (#409).
* Documents embedded in one another are read twenty deep, and the zip bomb guard allows twenty nested package
  entries and a thousand characters per byte, as Tika 4.2's limits do (#397).
* Dates are parsed as Tika 4.2's `TikaDates` parses them: a date without a zone stays without one, years outside
  1000 to 2200 are dropped, and a mail attachment's dates go to `fs:*` (#399). Archive entries carry `fs:created`,
  `fs:modified` and `fs:accessed`, zone-less where the archive stores local times (#402).

### Fixed

* An unknown content handler in a tika-server path is refused with 400 and Tika's message, not 404 (#396).
* An upload named `embedded` is read like any other (#395).
* With embedded documents as separate records, each starts from the metadata its container gave it: its entry name
  and dates (#408).
* A RAR entry that fails to extract records Tika's `RAR entry <name>` and the archive goes on (#407); an MP4 that ends
  cleanly carries no end-of-data warning (#406).

# 0.2.18 (2026-11-17)

### Changed

* PDF images are decoded with hayro-jbig2 0.4 and hayro-ccitt 0.5, which read more damaged JBIG2 and CCITT fax data
  instead of failing, and PDFs are parsed with lopdf 0.47; 7z and xz archives are read with sevenz-rust2 0.25 and
  lzma-rust2 0.25.

# 0.2.17 (2026-11-15)

### Performance

* Tesseract computes the tanh and logistic activations of its LSTM recogniser eight values at a time with AVX2, or
  four with NEON, from the same tables and with the same arithmetic as before, so every reading is bit for bit the
  same: OCR takes 18% to 25% less CPU per page, the 1873 *Neue Freie Presse* page 10.6 s where it took 13.7 s. The
  table entries are loaded in adjacent pairs, not gathered, since processors with the Downfall microcode
  mitigation gather slowly.
* A page in blackletter is read with the Fraktur model before it is read again with the model of its language, when
  its first reading shows the long s and detection finds blackletter, and that reading is kept without the second
  when it reads more lexically, as it always did in the end: the blackletter newspapers of the quality corpus are
  read three times instead of four, the 1873 *Neue Freie Presse* page in 18.8 s where 0.2.16 took 31.3 s, with the
  same text. A reading with the Fraktur model, which reads the long s itself, no longer has it restored by the
  dictionary.
* Tesseract recognises the words of a page on up to four threads when processors are free, each extra thread with
  a recogniser of its own loaded from the mapped model and freed when the page is read, and every reading is bit
  for bit the one a single thread makes: a single scan reads in about half the time, the 1873 *Neue Freie Presse*
  page in 8.1 s where 0.2.16 took 28.7 s with the two changes above, and the 1895 *Arbeiter-Zeitung* in 6.6 s where
  it took 24.5 s. Only processors no other reading holds are taken, so reading many documents at once is not
  slowed: the OCR documents of the quality corpus read in 42 s where 0.2.16 took 61 s, twelve at a time. A reading
  with a memory limit stays on one thread.

### Fixed

* An SVG image's root `<desc>` is written as a paragraph of its text as well as its `dc:description`, so an image
  whose description is all the words it has no longer reads as empty.
* Normalising text twice changes nothing again: a soft hyphen at the start of a line no longer lets a blank line more
  through, and a hyphen ending the word that starts the line after a URL left broken stays, where joining it made
  that line the URL's continuation on a second pass.

# 0.2.16 (2026-11-15)

### Fixed

* The x86_64 Linux release binary of 0.2.15 required glibc 2.36, as its relocations were packed; the release
  binaries run on glibc 2.35 again, and only builds in the development shell pack them. 0.2.15 was published as
  container images only.

# 0.2.15 (2026-11-15)

### Added

* OCR reads a page again with PP-OCRv5 when tesseract reads it with a confidence of 90 or less, in Latin script,
  Devanagari, Chinese or Japanese, and keeps the more confident reading (#207): worn, early and degraded print reads
  with half the character errors or fewer (the 1520 *Epigrammata* 16.0% to 4.5%, the 1605 *Quixote* 12.0% to 5.8%,
  1895 Devanagari 52.8% to 21.4%). The models are embedded in the OCR bundle and run in process with rten; the OCR
  report of such a page names the recogniser in `ppocr`.
* Such a page is first flattened by PaddleOCR's UVDoc and read again by tesseract, keeping that reading when it is at
  least 10 more confident (#228): a curled page, as photographed in an open book, reads with 2.4% character errors where it read with 58%. The
  OCR report of a flattened page says `unwarped`.
* Matroska and WebM files are read (#337), where Tika reads nothing of them: the cues of their text subtitle tracks
  (SubRip, SubStation Alpha and WebVTT, zlib-compressed or header-stripped), track by track in time order, the title,
  date, writing application, duration and global tags, the codecs, picture size and languages of the tracks, and the
  attachments, such as fonts and cover images, as embedded documents.
* PostScript and EPS files are read (#336), where Tika reads nothing of them: the title, creator, creation date,
  addressee and page count of their structuring comments, and page by page the text of the strings their program
  shows in a font whose encoding resolves (the standard and ISO Latin-1 encodings, resident fonts and the encodings
  a program builds, as an embedded Type 1 font's), with the show aliases of generators' procedure sets followed.
  A page whose text does not resolve is listed in `dijo:unresolved-text` rather than written as garbage, and an EPS
  file's TIFF or WMF preview is handed on, for OCR, where its PostScript does not give all of its text.
* ISO 9660 disc images are read as archives (#338), where Tika reads nothing of them: each file an embedded document
  with its path, size and dates, named by Rock Ridge where the image has it, else by Joliet, else by ISO 9660, files
  of several extents joined, symbolic links listed in `iso9660:symbolic-link`, and the volume's identifier,
  publisher, preparer, application and dates as metadata. An image of UDF alone, as most DVDs and Blu-ray discs are,
  is noted as such in its metadata.
* Microsoft Cabinet archives are read (#339), where Tika reads nothing of them: each file an embedded document with
  its name (UTF-8 where the cabinet flags it, else windows-1252), size and DOS modification time, out of stored, MSZIP
  and LZX folders, decoded a block at a time in bounded memory. OneNote packages, which are cabinets, are read the
  same way. A file of a Quantum folder, or one that starts or ends in another cabinet of a set, is recorded as
  unread, and the cabinets before and after are named in `cab:previous-cabinet` and `cab:next-cabinet`.
* RPM packages are read (#340), where Tika reads nothing of them: the name, version, release, architecture, summary,
  license, URL, packager, vendor and build time of the header as metadata, the summary, description and changelog as
  text, and each file of the cpio payload, compressed with gzip, bzip2, xz, lzma or zstd, as an embedded document.
  The stripped payloads of packages of files of 4 GiB or more, and of format 6 packages, are read by the files the
  header lists.
* Microsoft Project files are read for their plan (#341), where Tika reads only their summary information: MPP9
  (Project 2000 to 2003), MPP12 (2007) and MPP14 (2010 and later), the tasks in the plan's order as lists nested by
  outline level, each its name and its RTF notes, then the resources, each its name and notes. The project's
  properties its summary information lacks come from its own. A Project 2010 file is read whatever type its
  detection names; a file protected by a password to open it fails as encrypted, and one of an older format, as
  Project 98's, is not read.
* Microsoft Works word processor documents are read for their text (#342), where Tika reads only their summary
  information: Works 3 and 4 for Windows (the `MN0` stream, in the code page of each run's font) and Works 2000 to 9
  (the `CONTENTS` stream, in UTF-16), the header, body, text boxes and table cells, footnotes, endnotes and footer
  each a story of its own, fields, footnote marks and object placeholders left out. Works databases are read, as
  Tika reads them, for their summary information only.
* iCalendar files are read for their entries (#343), where Tika reads their property lines as plain text: each
  event, to-do and journal entry a section of its summary, start, end or due time, duration, recurrence rule,
  location, categories, organiser, attendees and descriptions, lines unfolded and values unescaped. Times in a zone
  are given in UTC, resolved by the calendar's own `VTIMEZONE` or the bundled time zone database; floating times are
  marked floating and dates stay dates. The calendar's name, description and product are its `dc:title`,
  `dc:description` and `xmp:CreatorTool`.
* Lotus 1-2-3 spreadsheets are read for their cells (#347), where Tika reads nothing of them: worksheets of Release 1
  and 2 (`.wks`, `.wk1`) and workbooks of Release 3 to 5 (`.wk3`, `.wk4`) and of 1-2-3 97 and Millennium (`.123`),
  sheet by sheet, labels without their prefix, numbers and the cached results of formulas in the cell's format
  (fixed, scientific, currency, percent, comma, the dates and times, hidden), `NA` and `ERR` as 1-2-3 shows them, and
  text decoded from LMBCS. The formats of 1-2-3 97 and later come from their formats database, cell comments are
  written in their cells, sheets are written as the xls parser writes them, and a file protected by a password fails
  as encrypted.
* vCard files are read for their cards (#344), where Tika reads their property lines as plain text: vCard 2.1, 3.0
  and 4.0, lines unfolded, values unescaped and quoted-printable values decoded in their `CHARSET`. Each card is a
  section of its name, nicknames, organisation, titles, roles, birthday, anniversary, email addresses (written as
  mail writes a mailbox), phone numbers and addresses labelled with their types, websites, categories and notes, with
  its agent cards nested in it. Photos, logos and sounds held in the card, in base64 or a `data:` URI, are handed on
  as embedded documents named after the card; those held elsewhere are listed by their URI, never fetched. The name
  of a file of one card is its `dc:title`.
* SVG images are read for the text they show (#345), where Tika reads all the character data of their XML, style
  sheets, scripts and RDF included: each `<text>` a paragraph, its tspans, text paths and links in document order,
  whitespace collapsed as SVG renders it unless `xml:space` preserves it, Inkscape's lines (and flowed paragraphs)
  broken as they are drawn, and the XHTML of a `<foreignObject>` a paragraph to each block. The root's `<title>` and
  `<desc>` and the Dublin Core of Inkscape's RDF metadata are metadata, a nested title a paragraph; images in `data:`
  URIs are handed on as embedded documents, for OCR. Nothing a link or the DTD names is fetched.
* AbiWord documents are read (#348), where Tika reads nothing of them: headings by their styles, list items nested
  in `ol` and `ul` by their level, tables, links, line breaks, footnotes, endnotes, annotations and text boxes, and
  header and footer sections in their own `div`s. The `<metadata>` is the document's Dublin Core, keywords and
  generator, its dates ISO local date-times (AbiWord saves them without a time zone); each `<data>` item is handed on
  as an embedded document. Gzip-compressed `.zabw` files are read through the gzip parser.
* Windows Help files (`.hlp`) of WinHelp 3.0, 3.1 and 4 are read (#350), where Tika reads nothing of them: each
  topic's title and text in order, its paragraphs, line breaks, tabs and tables, decompressed from LZ77 and from old
  or Hall phrase compression and decoded in the code page of the file's LCID, with the title, copyright notice and
  index keywords as metadata. Pictures and macros are not read.
* Apache Parquet files are read (#352), where Tika reads nothing of them: a table of the leaf columns' paths and of
  every row, row group by row group, every column written (text, numbers, decimals, dates, times and timestamps by
  their logical types, a list's values apart by spaces, nulls as empty cells). Data pages of version 1 and 2 in every
  encoding Parquet defines, compressed with Snappy, gzip, Brotli, Zstandard or LZ4, are read a page of each column at
  a time; the Thrift footer is checked whole, its nesting and sizes bounded, before anything is written. The writer,
  row and column counts, column paths and key-value metadata (`parquet:` keys) are metadata. LZO is not decoded, and
  an encrypted file fails as encrypted.
* Flash movies are read (#357), where Tika reads nothing of them: uncompressed, zlib or LZMA, decoded no further
  than the length their header declares. Static text is mapped through the code tables of its fonts, a line to each
  Y offset, and text fields give their initial plain or HTML text, paragraphs and list items kept; password fields are
  left out. The XMP of the Metadata tag and the version, frame rate, frame count and ActionScript 3 flag are metadata.
  JPEGs (and the PNGs and GIFs Flash stores in their place) and MP3 sounds are handed on as embedded documents;
  lossless bitmaps, other sounds and streamed sound are named in a warning.
* Apple disk images (`.dmg`) are read as archives (#355), where Tika reads nothing of them: their UDIF block map and
  its zlib, bzip2, ADC and LZFSE chunks are decoded on demand, and each file of each HFS Plus or HFSX volume becomes
  an embedded document with its path, size and dates, fragmented files read through the extents overflow file, hard
  links read as their files and symbolic links listed in `dmg:symbolic-link`. Raw images are read through their GUID
  or Apple partition map. APFS, HFS, sparse and encrypted images, and LZMA chunks, are reported as not read.
* Lotus Notes databases (`.nsf`) are read (#356), where Tika reads nothing of them: the title and ODS version, and
  the data notes' text, text lists, numbers, times, number and time ranges and rich text (paragraphs, line breaks,
  tables), with file attachments as embedded documents. What no documentation describes (LZ1- or Huffman-compressed
  attachments, Notes 4 and older, more than one page of bucket descriptors) is declined as unread, and encrypted
  documents fail as encrypted.
* tika-server 3 clients can switch to dijo by its base URL (#363). `PUT /tika/text`, `/tika/html`, `/tika/xml` and
  `/tika` with `Accept: application/json` answer tika-server 3's JSON object: the metadata in tika-server 3's keys and
  the content in `X-TIKA:content`. `/rmeta`, `/meta`, `/meta/{field}` and `/unpack/all`, which tika-server 3 and 4 both
  serve, carry each value under its 4.x key and its 3.x key (`X-TIKA:content`, `X-TIKA:Parsed-By`,
  `pdf:charsPerPage`, `access_permission:*`, …), named by Tika's own 3.x-to-4.x key table. `/tika/{handler}` now
  answers an `Accept` it has no form for with 406, as tika-server 4 does. `pdf:ocr-page-count` (`pdf:ocrPageCount`)
  counts the pages Tika 4.1 would OCR, including those dijo OCRs itself, rather than none under AUTO, so a client
  can tell that a scan was already read.
* BitTorrent metainfo files are read (#354), where Tika reads nothing of them: the torrent's name, its comment, its
  files with their sizes (version 1 `files`, version 2 `file tree` or the single file, padding files left out) and its
  announce URLs, as text, and the name, comment, creating client, creation date and announce URLs as metadata. The
  bencoding is checked whole, its nesting and lengths bounded, before anything is written; piece hashes are not read.
* TeX DVI files are read for their text (#353), where Tika reads nothing of them: page by page, the characters of
  their `set` and `put` commands, words and lines told apart by how far the commands move between them, decoded in
  the encoding of each font's name (OT1, OT1 italic and typewriter, T1, OML and OMS of the Computer Modern, European
  Computer Modern and Latin Modern fonts), accents composed with their letters. A font of another encoding is not
  guessed at but named in a warning. The preamble's comment and the date TeX writes in it, and the page count, are
  metadata.
* AutoCAD DXF drawings are read for their text (#351), where Tika reads nothing of them: ASCII and binary drawings,
  each `TEXT`, `MTEXT` (its chunks joined, its formatting codes dropped, a paragraph to each `\P`), `ATTRIB` and
  `ATTDEF` value and dimension text (its measurement in place of `<>`), in the order they are drawn, the blocks'
  first; the `%%` control codes and the `\U+` and `\M+` escapes resolved, strings decoded from `$DWGCODEPAGE` or
  UTF-8 from AutoCAD 2007 on. `$ACADVER` is `dxf:version`, `$TDUCREATE` and `$TDUUPDATE` the created and modified
  dates, and the `DWGPROPS` drawing properties are metadata as those of a DWG drawing are. Binary DXF files are
  now detected from their bytes, which Tika's broken magic misses.
* Scribus documents are read (#349), where Tika reads nothing of them: the story of each text frame once, from
  the first frame it is threaded through, in the order of the master pages, the pages (top to bottom, left to
  right) and the pasteboard, with headings by their styles, tables by rows, line breaks, tabs and hard spaces, and
  frames anchored in the text after their paragraph; images kept in the document are handed on as embedded
  documents. The `DOCUMENT` information is the document's Dublin Core, keywords, page count and creator tool.
  Documents of Scribus before 1.3.4 that are not well-formed XML, as their raw control characters make them, are
  left unread; gzip-compressed `.sla.gz` files are read through the gzip parser.
* Lotus Word Pro documents are read for their text (#346), where Tika reads nothing of them: those of Word Pro 97 and
  later, as LibreOffice's import reads them, small files whose stream is imploded included. Division by division, the
  headers, the body, the footers and the frames on its pages, with tables written as tables of their rows and cells,
  frames and notes where their paragraphs anchor them, and footnotes and endnotes after the paragraph that marks
  them; the text of each run in the code page its modifiers give. The description, keywords, author and creation and
  revision times of the document's data are metadata. A Word Pro 96 document is not read.

### Changed

* OCR reads stained paper with its background normalised when a strip of it reads clearly better so (#386: the 1933
  Kronen-Zeitung page from 83% to 11% character errors), each script of a page in several with its own model (#388:
  a page in seven scripts from 29% to 97% of its words), Korean pages detection misnames with the Korean model and
  Hangul pages as one column of lines (#364, #379: Korean scans from 53% to 0.5% character errors), PP-OCR's unsure
  characters by the page language's word list (#371), PP-OCR lines that run aslant along their slant (#374), and
  tables tesseract finds on scans as tab-separated cells (#376).
* Text, JSON, Markdown, pages and elements output leave out the targets of a PDF's link annotations, which are not
  text on the page (`--no-normalize links` keeps them); two-column PDFs are read in reading order beside rotated
  running heads and figure labels, and a dash drawn as overlapping hyphens reads as one (#385).
* Dehyphenation keeps a hyphen before a capital or a digit, joins words in capitals, words ending a line in a soft
  hyphen and URLs broken after a slash (#385).
* Each e-mail message, attached message and mbox entry starts with its subject as a heading (#383).
* An OpenDocument spreadsheet writes only the page styles its sheets are printed with, without LibreOffice's
  placeholder text (#387).
* `pdf:ocr-page-count` counts the pages Tika 4.1 would OCR, including those dijo OCRs itself (#363).

### Fixed

* A PDF whose letters LibreOffice draws dot first, as Arabic, read as one-letter words and was replaced by OCR (#384).
* Romanian in ISO-8859-16 decoded with cedilla s and t, as Tika's junk filter turned it into ISO-8859-2.
* LZX in CHM and CAB files is decoded by dijo's own port of libmspack's decoder (#361): a call to offset 0 is
  translated as the specification says, and hostile repeated offsets fail cleanly instead of panicking.
* Scribus 1.7 documents (#381) and the PostScript dvips writes (#382) read as empty; DVI files lost what LaTeX sets in
  TS1 fonts (#390).
* A page tesseract reads in its Japanese script counted as in no language (#360); a PP-OCR line outside every block
  went to the end of the page (#358); a page with no text blocks had its layout analysed three times (#359).
* SQLite's CVE-2026-119375 (RUSTSEC-2026-0459): rusqlite 0.42.

### Performance

* PP-OCR runs on rten 0.28 (#323), with its models embedded so every process shares one copy (an idle OCR worker
  holds about 73 MB less), a stride-1 depthwise convolution path, a buffer pool that frees what cannot fit, and
  BatchNorm folded into the weights at build time: PP-OCR pages take up to 15% fewer instructions than in 0.2.14,
  and an unconfident page frees the engines of the scripts it did not keep (1895 Devanagari peaks at 258 MB, 281 MB in
  0.2.14).
* Charset detection looks up its model by script and scans a declaration once (#378); a CHM page's charset is detected
  once (#370): CHM files take about a third less CPU.
* The XML reader takes 14% fewer instructions on spreadsheets; builds in the development shell, against glibc 2.44,
  pack the executable's relocations, so every run starts in about 4.5 million fewer instructions; scripts overlooked
  on an unconfident page are tried on a strip first (#380). Every format group of the benchmark takes fewer instructions than in 0.2.14.

# 0.2.14 (2026-10-28)

### Added

* `dijo health` checks that a server is up, for container healthchecks: it asks the server at `DIJO_LISTEN` (an
  unspecified address through loopback) for `/healthz`, or with `--ready` for `/readyz`, and exits 0 when it answers
  200, or 1 with the reason on standard error (#321). The image declares it as its healthcheck, so Docker and Compose
  report the server's health with no configuration.

# 0.2.13 (2026-10-27)

### Added

* The server answers the rest of tika-server 4.1's API, so a Tika client can switch to dijo by its base URL alone
  (#320): `/tika/{text,html,xml,md,json}`, `/rmeta`, `/meta`, `/unpack`, `/detect`, `/language`, `/version`,
  `/parsers`, `/detectors` and `/mime-types`, and the `/detect/stream` and `/language/{stream,string}` paths and
  `Accept` types of `PUT /tika` of tika-server 3. Uploads may be named in `Content-Disposition`. The README lists
  where the answers differ from tika-server's.
* `--format markdown` writes headings, list items and paragraphs as Markdown, as tika-server's `md` handler does.

### Fixed

* A request the server rejects before reading its body (an unknown endpoint, a bad query or header, a full server) is
  answered once the body is read, so that the connection closing after the answer cannot reset it: macOS clients lost
  the answer to such a reset.

# 0.2.12 (2026-10-27)

### Added

* The server answers tika-server's `PUT /tika` and `GET /tika`, so a Tika client can switch to dijo unchanged.
  `PUT /tika` extracts plain text with the passwords of `Password` and the languages of `X-Tika-OCRLanguage`. It
  ignores the OCR and timeout tuning headers, since dijo decides those itself, and refuses any other `X-Tika-` option.

# 0.2.11 (2026-10-24)

### Changed

* Every build reads with the tesseract it carries and never with one found on `PATH`: the static executable links it,
  and every other build embeds the OCR bundle, which a build now requires (`DIJO_OCR_BUNDLE`; `just ocr-bundle`
  assembles one, and the Nix development shell provides one). A source build without it fails to compile, and HEIC
  and AVIF images are decoded by the bundled decoder, not `heif-dec` (#317).
* A document its parser fails on is the client's to fix: the server answers `422` with category `corrupt`, not `500`
  with `internal`, unless its cause says it is encrypted, too large, too slow or unsupported (#314).

### Fixed

* A page tesseract splits into many small words, such as a scan decoded to noise, no longer hangs paragraph
  detection, which walked the page from its start once a line: such a page now reads in seconds (#316).
* A damaged AV1 frame no longer aborts the process from inside the AV1 decoder: rav1d is pinned to its unreleased fix
  (#313).
* A server whose executable was replaced or deleted while it ran still starts workers, from the running image (#312).
* OCR uses less memory: no more readings and pages run at once in a process than its processors, idle tesseract engines
  share one bound list, an engine keeps no adapted classes or universal ambiguities its model never uses (a chi_sim
  engine takes 9 MiB instead of 43), and glibc maps blocks of 4 MiB or more on their own (#305, #307, #308, #309,
  #311).
* Small text beside photos is enlarged for OCR by the height of the runs shaped as lines of text (#306).
* XLSX sheets are searched for protection as they inflate, spooling none to disk (#247).

# 0.2.10 (2026-10-23)

### Fixed

* A damaged TIFF whose directory claims more tag values than the file holds no longer aborts the process
  reserving memory for them: what a TIFF's tags and compressed strips may allocate is bounded by the file's size.

# 0.2.9 (2026-10-23)

### Changed

More needless work removed from hot paths, with output unchanged (#268 to #304):

* HTML and XHTML: element names are compared without building them, attributes are filtered as they are read, and
  references resolve without building strings (#268, #270). The normaliser keeps its buffers across chunks (#269), and
  the server reads worker frames into one buffer (#271).
* OCR and images: an image with alpha is encoded for tesseract once, skew detection projects pixels through tables,
  pixels are converted, oriented and pasted without dispatching on each, and ICC colours convert without allocating
  (#272, #273, #276, #277). DjVu IW44 places coefficients by table and inverts columns a row at a time; JB2 keeps its
  pixel contexts in rolling registers (#274, #275).
* XML: known XHTML names are borrowed, SAX gets a start tag's declarations without copied attributes, and namespace
  prefixes resolve through a map (#278, #279, #280). OLE2 sizes a stream's loop detector by its chain (#281), and the
  fixed cell value formatters are built once (#282).
* PDF: an operator is described only when it fails, keywords are searched with memmem, stream data is copied only
  when a filter needs it owned, and a line's font runs merge through a priority queue (#283 to #286).
* Archives, mail and MIME: RAR filters run in the VM's memory, WARC's machines take a generic callback, magic regexes
  rule out regions by their first characters, OPC parts are keyed once, mail dates use a constant month table, and
  name extensions are looked up without collecting suffixes (#287 to #292).
* Office: Access text is decoded directly, workbooks no longer allocate per cell, DOC table rows take their start as
  read, and EPUB indexes its entries once (#293 to #296).
* MAT, DBF, OneNote, source code, FictionBook and ISA-Tab avoid per-value and per-line allocations and linear
  searches (#297 to #304).

# 0.2.8 (2026-10-23)

### Changed

Needless work removed from hot paths across the formats, with output unchanged (#230 to #267):

* JPEG: entropy-coded data is decoded through a bit buffer and a lookahead table, and each component is upsampled
  once and converted in place (#230, #231). OCR prepares an image once per orientation rather than once per retry,
  reusing its grey and analysis images (#232).
* Spreadsheets: whether a format is a date format is remembered, the powers of ten of General number text are
  computed once, and a cell's format is looked up once without allocating (#234, #235, #236). XLS strings are read as
  one slice and skipped without being built (#240, #241); XLSX and XLSB cells borrow their values, references and
  formats, and XLSB hands on a cell's column instead of formatting and reparsing its address (#245, #246).
* PDF: CMap codes are read without a buffer of their own, a glyph's text is resolved once, a code's CID range is
  found by search, and image samples and single-sample colours are converted through tables; bitonal images and
  CCITT black runs are written without per-pixel work (#252 to #258).
* AES is decrypted a run of blocks at a time (#237). Written text is checked and escaped by bytes, and the XML
  parser keeps non-ASCII text and attribute values on its fast path (#238, #239).
* DOC text is decoded straight into its output, RTF picture data a run at a time, and xls drawings are checked
  without inflating their metafiles (#242, #243, #244). DOCX runs keep their text buffer (#251).
* Plain text and CSV are written from the decoded pieces as they are, and text output splits XHTML a run at a time
  (#248, #249). With a cache, an input is hashed once (#250).
* Mail: base64 is decoded through a table and the boundary searcher is built once (#259, #260). MIME magic anchors
  are found when the tables are generated (#261); ZIP entry names are decoded once (#262); SQLite columns are
  classified once per table (#263).
* SAS column formats are classified once and decompressed runs filled as slices; MAT tag data is read in pieces;
  OneNote superseded objects are compacted in one pass; XMP array items skip a quadratic duplicate scan (#233,
  #264 to #267).

# 0.2.7 (2026-10-22)

### Added

* Blackletter (Fraktur) is read with tessdata's `deu_latf`, now bundled: a page whose reading shows the long-s
  signature and that detection reports as Fraktur is read again with it, and the reading with more words of the
  language is kept. Two 1895 Fraktur newspaper pages read with a character error rate of 0.057 and 0.162 instead of
  0.118 and 0.213 (#225).
* A PDF's first page read by OCR starts in the language its doubtful text layers show or its `/Lang` declares.

### Changed

* With the automatic OCR language, the first image of a file is read once, in the language of a strip of six of its
  lines, rather than whole in `script/Latin` and again: about a fifth less CPU on Latin-script scans (#218).
* Tesseract is built to keep word images as Pix rather than round-trip them through PNG (#217), its LSTM writes
  convolution windows and int8 time steps in place (#223), and it skips its fixed-pitch test (#219): a page reads with
  up to a quarter fewer instructions and the same text. A test fails when tesseract selected no SIMD dot-product
  kernel (#224).
* Rotating and resizing an image for OCR reads its pixels without matching its kind for each one: a skewed scan takes
  about a fifth less CPU (#216). Dehyphenation copies only words it has not seen, about 15% less CPU on long
  documents (#215).
* The command line holds glibc's allocator to as many arenas as the process's processors, so a long-running server's
  memory stays level.

### Fixed

* A page under uneven lighting has its grey image divided by its background, so the recogniser no longer reads the
  shadow: a page under a sharp-edged shadow reads without errors instead of a character error rate of 0.301 (#227).
* A large OOXML package is opened at the offset its end record gives instead of being scanned, so a 512 MiB DOCX peaks
  at 78 MiB again instead of 526 MiB.
* A worker process whose extraction overran its timeout is replaced, so the parse it left behind can no longer keep
  allocating.

# 0.2.6 (2026-10-20)

### Added

* OCR restores the long s of early modern print, which tesseract reads as f (`fu cafa` for *su casa*), by the
  dictionary of the page's language model, on a page with at least three such words (#210).

### Changed

* Tesseract reads its models' dictionaries in place in the mapped model file, so every process shares one copy of
  them: reading a Latin page peaks at 191 MB instead of 305 MB, and each worker process holds about 85 MB less (#211).
* With the automatic OCR language, a page of a known language is read once rather than four or five times (#198), a
  page waits for the pages before it rather than guessing their script, and an image is enlarged only when its lines
  are small, not its specks (#199): pages of old print read with a third less CPU and a lower peak.

### Fixed

* Scans set in columns read column by column: tesseract is told the resolution an image records or was rendered at,
  and no longer runs a column's lines into the title beside it (#209).
* `--format pages` learns running headers and footers from every window of pages instead of the first eight, from left
  and right pages apart, and despite OCR misreadings, so a book that opens with front matter has them moved out (#201);
  a page that is nothing but its running line keeps it as its text (#213).
* The blocks of an OCR'd page are read from the top down where they share width, so a verse above prose comes first
  (#200).
* Chinese, Japanese and Thai scans are read without a space between every character (#205), a Thai scan is no longer
  dropped as noise (#203), and a Hebrew scan is read in Hebrew rather than Thai (#204).
* A PDF page that scales its text through the CTM, as macOS Quartz writes it, reads its lines apart instead of
  interleaving them (#212).
* An empty table cell written as `<td/>`, as spreadsheets write them, keeps its tab and no longer joins the next
  heading to the following text when splitting pages or elements (#214).

# 0.2.5 (2026-10-20)

### Fixed

* No reading depends on the machine's time zone any more: property list dates and MSG submission dates are read in
  UTC (#193).
* Numbers are no longer wrapped the way Java's `int` and `long` wrap them: a PDF number that no `int` holds counts as
  missing rather than wrapping around, and a date past what a `long` of milliseconds holds is no date (#193).
* An unmappable Big5 character in a Word 6/95 document is U+FFFD rather than `?` (#193).
* An XML document switches to its declared encoding right after the declaration (#193).
* Excel formats are written as Excel shows them: `0.##` writes 5 as `5.`, times are rounded to the fraction of a
  second the format shows, and Japanese eras (`ggge`) and the `B1` calendar prefix are written (#193).

# 0.2.4 (2026-10-20)

### Added

* OCR models for every national language of Europe in the release binaries. Without `--ocr-lang`, each page is read
  again with the model of the language detected in it, so a Spanish scan reads with `spa` rather than `script/Latin`.

### Fixed

* `--format pages` writes a record for every page, with empty text for a blank one, instead of skipping it (#196).
* `--ocr-lang` (and the server's `ocr_lang`) with a model that is not installed is a usage error (exit 2, HTTP 400)
  listing the installed models, rather than every page failing as an internal error; OCR errors no longer name Java
  exception classes (#195).
* A page without text, such as a patterned endpaper, no longer comes out as OCR noise in another script: a reading
  with low confidence that is mostly digits and marks, or in no detected language, is dropped and reported as
  `"noise":true` in `metadata.ocr` (#194).

# 0.2.3 (2026-10-20)

### Added

* Pack200 archives (`.pack`, `.pack.gz`): unpacked natively into the jar they were packed from, so
  every format Tika reads is now read.

# 0.2.2 (2026-10-20)

### Renamed to dijo

Migration from extractous:

* Binary `extractous` is now `dijo`; crates `extractous-*` are `dijo-*` (`extractous` CLI crate is `dijo`).
* Environment variables `EXTRACTOUS_*` are `DIJO_*` (`DIJO_FORMAT`, `DIJO_JOBS`, `DIJO_PASSWORD`, `DIJO_OCR_BUNDLE`, ...).
* Server headers `X-Extractous-Password` and `X-Extractous-Filename` are `X-Dijo-Password` and `X-Dijo-Filename`.
* Metadata keys `extractous:*` are `dijo:*`; parser names `extractous::*` and `ai.yobix.*` are `dijo::*`.
* Prometheus metrics `extractous_*` are `dijo_*`; the container image is `ghcr.io/stubbedev/dijo`.

### Removed

* Apache Tika, GraalVM and JNI: every format is read natively, and neither building nor running needs Java.

### Added

* HWP 5 (Hancom Office) documents, including distribution documents.
* VBA macros from DOCX, XLSX, XLSB and PPTX with `extract_macros`.
* Multi-valued MSG properties; MSG streams that end early are read as far as they go.
* Access databases where one OLE object or system catalog is damaged are read around it.
* Excel number formats as Excel displays them: quoted text in dates, elapsed times, `?` placeholders,
  thousands scaling, engineering notation, accounting zero sections.

### Fixed

* Ports no longer reproduce JVM accidents: entries come out in document order instead of Java
  hash-map order (PDF CMaps and encodings, PowerPoint, mail, media, EPUB, ...), malformed text decodes
  as WHATWG specifies, and a FLAC duration overflow, a lost UTF-16 BOM character and wrapping XLSX
  cell references are fixed.


# [](https://github.com/yobix-ai/extractous/compare/v0.1.5...v) (2024-10-30)


### Bug Fixes

* add criterion benchmarks ([5858356](https://github.com/yobix-ai/extractous/commit/585835623bb7c098e4359636d8d028af4835d699))
* fixed issue 16 and added test case ([03062be](https://github.com/yobix-ai/extractous/commit/03062beca1eceede16878707dc2647b71848b65e))
* minor fix to build script ([8ac14b8](https://github.com/yobix-ai/extractous/commit/8ac14b8d36c8a8d733c08a123686d02c52bcf5bb))



## [0.1.5](https://github.com/yobix-ai/extractous/compare/v0.1.4...v0.1.5) (2024-10-29)


### Bug Fixes

* don't copy libs to same dir ([e5dad2f](https://github.com/yobix-ai/extractous/commit/e5dad2f7434b8cae58b6aa61c0c66165473aa35f))
* don't create graalvm archive if download fails ([2c84a50](https://github.com/yobix-ai/extractous/commit/2c84a5005bbea993d57e187a1f7f7f73ca8c3f87))
* don't include static lib on windows + bump release version ([02ed47f](https://github.com/yobix-ai/extractous/commit/02ed47fd79572acc671309188adb8dcb2995592a))


### Features

* implemented windows support + updated readme with ocr ([17b5663](https://github.com/yobix-ai/extractous/commit/17b5663b4f852396646ec43c03f0fb888825d750))



## [0.1.4](https://github.com/yobix-ai/extractous/compare/v0.1.3...v0.1.4) (2024-09-18)


### Bug Fixes

* remove unenessary liftimes ([b321df6](https://github.com/yobix-ai/extractous/commit/b321df6e743273ed02b229cf152b9554f610914e))
* tolerate invalid utf8 chars when converting to string ([24a45e7](https://github.com/yobix-ai/extractous/commit/24a45e79740ad69aca3bdddf182aa56b64640965))


### Features

* add buffer to JReaderInputStream and reuse it to not call new_byte_array on every read ([881d919](https://github.com/yobix-ai/extractous/commit/881d9190f7047163a497d2b2e578eca1f7b890ef))
* refactor examples ([8a7f9a3](https://github.com/yobix-ai/extractous/commit/8a7f9a3ba7b5db4e07a07efbe516dfbdcd52f79d))



## [0.1.3](https://github.com/yobix-ai/extractous/compare/v0.1.1...v0.1.3) (2024-09-11)



## [0.1.1](https://github.com/yobix-ai/extractous/compare/a86462cc49b77f9e17b8faade80edaf679edf225...v0.1.1) (2024-09-11)


### Bug Fixes

* add missing jni entry for parseToString method ([21cf299](https://github.com/yobix-ai/extractous/commit/21cf299cc4d3c952d7ebaa793b9a5c4e16069d64))
* add more reahability data ([fd2cb3a](https://github.com/yobix-ai/extractous/commit/fd2cb3ad0a1af19814350d61b533117273f65a8a))
* move lib artifacts to deps folder ([b150ca9](https://github.com/yobix-ai/extractous/commit/b150ca9f316352b488eff06904555c0d0620c6ce))
* return StreamReader when extracting ([b20209a](https://github.com/yobix-ai/extractous/commit/b20209a9e49c19565fabe6ead799519d5582e010))
* update reachability data ([77a0aae](https://github.com/yobix-ai/extractous/commit/77a0aaef42beb1fe61dd2b93aad9a1c24a1b74c8))
* update tika-native ([e009af9](https://github.com/yobix-ai/extractous/commit/e009af9a942e9e861ae985d6629356c89dd28534))


### Features

* add jni helper functions to print to stderr in case of java exception is thrown ([2b7d641](https://github.com/yobix-ai/extractous/commit/2b7d641e137818681bca63c0f3c156e4c76dbd09))
* add StreamReader struct and make JReaderInputStream takes a GlobalRef ([4bfa895](https://github.com/yobix-ai/extractous/commit/4bfa895b7f97c4a5467e0ae3fd6c252f272e3b03))
* add tika-native source files ([78344e8](https://github.com/yobix-ai/extractous/commit/78344e88d7e9b14478ea83196659f9ab0c381a12))
* better error reporting ([1e96cf5](https://github.com/yobix-ai/extractous/commit/1e96cf525ec56aa362904fbb71c914684027d5a1))
* implemented extracting to a streamed reader ([b6533be](https://github.com/yobix-ai/extractous/commit/b6533be5507f3513e17d4677b477e6e6a6cc6bc6))
* initial integration of tika-native into rust ([579e6cd](https://github.com/yobix-ai/extractous/commit/579e6cd73d53088feca5f41be80dab4026d485f8))
* initial project sturcture ([a86462c](https://github.com/yobix-ai/extractous/commit/a86462cc49b77f9e17b8faade80edaf679edf225))
* introduced extractor builder pattern ([6d091f8](https://github.com/yobix-ai/extractous/commit/6d091f84c70a2f4338921e6c801bc0b4a8942603))
* parseFile with all config wrapper objects ([a7c39c4](https://github.com/yobix-ai/extractous/commit/a7c39c43d37cb92e63b1714264898c733b0ea6f5))



