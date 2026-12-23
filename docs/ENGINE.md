# Engine design

How the background engine stores, finds and searches files. `ARCHITECTURE.md` has the overview; this file has the rules the code must follow.

## Rules that hold everywhere

1. **SQLite is the only source of truth.** Anything held in memory can be rebuilt from it.
2. **Spotcast never changes a user's files.** They are opened read-only.
3. **A missing file is not always a deleted file.** Entries are removed only when the folder that held them was read successfully.
4. **Results and job completion are saved in one transaction.** Being killed at any point loses no work that was reported as done.
5. **File events are only hints.** The watcher says where to look; the scanner decides what is true.
6. **Errors and logs never contain file contents or search text.**

## Database

One file, `spotcast.db`, in the Spotcast data folder.

- Write-ahead logging, `synchronous = NORMAL`, foreign keys on, 5 second busy timeout.
- One writer connection behind a lock. Any number of read-only connections, so searching never waits for indexing.
- The version is kept in `user_version`. Each migration runs in one transaction that also sets the version. A database from a newer Spotcast is refused and left untouched.
- `application_id` marks the file as ours, so another program's database is refused.

### Tables

| Table | Holds |
|---|---|
| `settings` | Key and value pairs, such as whether indexing is paused |
| `folders` | Folders the user chose, with their state and whether text in their pictures is read |
| `files` | Every file and folder found inside them |
| `sections` | Text taken from a file: a block of lines, a page or a slide. `ocr` is 1 for text read from a scanned page |
| `scanned_pages` | Pages of a PDF with almost no text but a picture over the page, and the key of the reader that read each one (NULL: not yet) |
| `sections_fts` | Keyword index over `sections`, kept in step by triggers |
| `passages` | Parts of a section sized for the text model, as byte ranges |
| `images` | Width and height of a photo, as shown (after rotation) |
| `thumbnails` | A small JPEG for each photo |
| `image_text` | One row per picture read for text: the reader's key and the hash of the contents it was read from |
| `image_vectors` | One vector per photo and model. `seq` goes up on every write |
| `passage_vectors` | One vector per passage and model. `seq` goes up on every write |
| `embedded_files` | Per file: the model key its passages were cut for, and whether every passage has a vector |
| `jobs` | Work that is waiting, running or has failed |
| `usage` | What the user opened: apps and files, with a score that halves every 14 days |

Notes:

- File ids are never reused, so an old id can never open a different file.
- `files.parent_id` points to the containing folder, and is empty for items directly inside a chosen folder. Deleting a folder row deletes everything below it.
- Paths are stored as text. File names that are not valid Unicode are skipped and counted.
- Never use `INSERT OR REPLACE` on `sections`. It skips the delete trigger and corrupts the keyword index.
- Folder states: `new`, `ready`, `unavailable` (cannot be read, perhaps unplugged) and `emptied` (reads as empty although it held files before).

## Crashes and repair

Being killed loses nothing that was reported as done (rule 4, and WAL). This section covers what is left: jobs in work, a clean stop, and a database damaged by something else.

**Stopping.** A clean stop (SIGTERM or SIGINT) takes a few seconds at most and uses up no attempt. The PDF readers (text and page pictures) are killed by the engine, and their job is queued again with no wait and without counting the try. Embedding stops between slices and photos between groups, keeping what was saved. Other work, such as reading the text of one picture, is finished first. `systemctl stop` and Ctrl-C also signal the PDF child programs; they catch the signal and go on, so the signal alone never looks like a broken file. Work that takes longer than the service manager's 20 seconds is killed, and counts like a crash.

**Kills and attempts.** A job in work during four kills is marked failed although its file may be fine. It takes four kills that each land in the same job, after waits of 10 seconds, 1 minute and 10 minutes, with nothing saved in between. A scanned PDF or a long document starts again at no attempts each time it saves a page or a slice, so only a page or a passage that brings the engine down every time runs out. `spotcast retry` or a change to the file queues it again.

**Running marker.** `engine.running` is made in the data folder after the lock is taken and removed at the end of a clean stop. Finding it at start means the last run did not end cleanly.

**Check.** Only after an unclean end: `PRAGMA quick_check`, `PRAGMA foreign_key_check`, and FTS5's integrity check with the comparison against the stored text. If only the keyword index is wrong it is built again (`'rebuild'`) and everything is checked again. These checks cannot see bytes changed inside a stored vector or thumbnail: there are no checksums. On a database of 1 GB (80,000 files) they took 6.5 s in a release build, and the engine does not answer during them (measured while other builds ran, so provisional). A start after a clean stop does none of this.

**Clients during the check.** The engine listens before it opens the index, so `spotcast search`, `status` and the other commands wait for the check to end and then answer. A second `spotcastd` says that Spotcast is already running. The launcher gives a `hello` 2 seconds, so it then says that the engine is starting, tries again, and connects by itself when the check ends.

**Repair.** A database that fails the check, or that SQLite calls corrupt while it is opened or first read, is made again:

1. The folders (path and the picture text switch), settings and usage are read from the damaged file, each table on its own, and checked as if the user had just given them. A chosen folder that cannot be seen now, such as an unplugged drive, is kept.
2. They are written to `spotcast-new.db`. When it is complete it is renamed to `spotcast-rebuilt.db`.
3. The damaged files move to `spotcast-damaged.db`, and the new one takes the name `spotcast.db`. A start that finds `spotcast-rebuilt.db` finishes this step, so a kill at any point loses nothing.
4. The normal scan builds the index again. Until the next start `status` says that the index was damaged, or that not all folders could be read from it.

**The damaged copy** holds the text of the user's files and may be gigabytes, so it is removed, with its `-wal` and `-shm`, as soon as the new database is in use. The exception is a repair that could not read all the folders: then it is kept and `status` names it. It is removed at the next start that has a chosen folder; with none, it stays until there is one. This is looked at on every start, so a kill at any point cannot leave it behind.

Never repaired: a database from a newer version, a file that is not ours, and any failure that is not damage (a full disk, a locked file, permissions). A file whose first 100 bytes are destroyed cannot be told from a foreign one, so it is refused with a message that names it and says to move it away.

**Damage while running** is logged once and `status` says "The index is damaged. Restart Spotcast to rebuild it." The marker is then kept at stop, so the next start checks.

## Scanning

- Chosen folders are stored as absolute real paths. A folder inside, or containing, one already chosen is refused with a clear message.
- Excluded folders are kept in the settings. They lie strictly inside a chosen folder and are compared by whole path components, so `/a/bc` is not excluded by `/a/b`. A folder that does not exist yet may be excluded. The scanner and the watcher both skip them. Changing the list scans every chosen folder at once, so entries under a newly excluded folder go, and a folder brought back comes back. A folder whose only contents are excluded is not empty, so it is never marked emptied.
- `.gitignore` files are respected inside git repositories, but files above the chosen folder are never consulted.
- Symlinks are not followed. Other mounted drives are not entered; they can be added as their own folder.
- Hidden files and folders are skipped. So are dependency, cache and SDK folders, recognised by name or by a marker such as `CACHEDIR.TAG` or `pyvenv.cfg`.
- Key files, password databases and similar can be found by name, but their contents are never read.
- A file has changed if its size or modified time differs. The text job then hashes the contents, and leaves the index alone if they are the same.
- A missing file and a new file are treated as one move when the match is unique, size and modified time are equal, and either the name is the same or the modified time has a fractional second. Its index data is kept.
- If a folder cannot be read, everything known below it is kept. If a whole chosen folder is missing or suddenly empty, its entries are kept and its state says so.
- A second scan of an unchanged folder writes nothing.

A partial scan uses the same walk, limited to the folders that changed, so both apply the same rules.

## Watching

- Linux watches each indexed folder separately, so skipped folders cost nothing. Other systems watch each chosen folder as a whole.
- Events are collected until it has been quiet for 300 ms, or for 1 second at most, and then the affected folders are scanned.
- If the system drops events, the whole chosen folder is scanned again. A full scan also runs periodically.
- If the system's watch limit is reached, the engine keeps working, reports how many folders are unwatched, and relies on the periodic scan for those.

## Jobs

- One row per file and job kind. Queuing it again raises its `generation`.
- Claiming a job saves `running` and adds one to `attempts` before any work starts. After a crash, running jobs return to the queue. A file that keeps crashing the engine therefore runs out of attempts instead of looping.
- A job that has been tried before is claimed alone, so it cannot take others down with it.
- Finishing saves the results and deletes the job in one transaction, only if the generation is unchanged. Otherwise the file changed during the work, so the results are dropped and the newer job runs.
- A job whose file is not at its path when its run ends is not finished: it waits, without counting the try, and whatever the run found is dropped. The file may have been renamed before the scanner saw it, and the job must then run under the new name. The wait is 1 minute, then 10 minutes, then 1 hour. The scanner's move makes it due at once; a removed file takes its job with it. Embed jobs read only the database and are not held back.
- Jobs of a chosen folder that is `unavailable` or `emptied`, such as one on an unplugged drive, are not claimed. They are counted as blocked, not as waiting or left, and nothing is written for them until the scan that finds the folder again. They are set aside by taking 1,000,000 off their priority when the folder's state changes, so the claim does not read past them.
- A write that fails for lack of room costs no attempt. The job waits 30 seconds, and `status` says that the disk is full until a batch is saved again.
- A temporary error is retried after 10 seconds, 1 minute, then 10 minutes. A permanent error, or a fourth failure, marks the job failed. It is tried again when the file changes.
- Pausing survives a restart. On battery, the worker rests for three times as long as it works. The battery setting changes that: `pause` claims no work on battery, and `normal` does not rest. The power is looked at again every 10 seconds while work is held back, since no event comes when it changes.
- A job whose kind is not ready, such as a photo job without its model, stays queued. It is counted as blocked, not as waiting, and nothing wakes up for it. The same holds for a kind switched off in the settings (`contents` for text, PDFs, scanned pages and passage embedding, `photos` for photos, and both for text in pictures). Switched-off work is never counted as left or as a problem.
- A run can stop early with `Unfinished` (embed jobs do, see Embedding passages). Then the job goes back to the queue at once with its attempts at zero, since something was saved, and it is neither a failure nor done. Its time counts towards the speed, but no job does. A job queued meanwhile with a higher priority runs first.
- Embed jobs are not in `waiting`, `retrying`, `running`, `failed` or `failures`, because they are not files that are left or broken. They are reported as `meaning`, see Messages.
- Progress is `done` (jobs that finished a try since start) and `left` (queued or running). The time left is measured: the worker keeps finished jobs per kind, with the wall-clock time they took including any rest on battery, for the last 5 minutes of work or 500 jobs. Idle time is never recorded. There is no estimate until 20 jobs of the kind have finished since start, and none while paused, held by the battery setting, blocked, or with nothing left. Photos add the text time left, when that is known.
- PDF jobs run one at a time, in their own child process (see Documents). A PDF whose library is missing is blocked like a photo without its model.
- A handler that holds memory is asked to free it when the queue is idle or paused. Once it has nothing to free, it is not asked again.
- **Index size limit.** The setting `max_index_mb` is the most space the index may use, in megabytes of 1,048,576 bytes. It is off by default, and the smallest limit is 100. The size is the space in use: (`page_count` - `freelist_count`) * `page_size`, read with three pragmas. The file itself does not shrink when rows are deleted, so its length is not used. Models, the log and the `-wal` file are not counted. Each run checks the size before it claims a batch, so a batch may pass the limit by its own size, but none starts after that. At the limit every kind of job is held: it stays queued, is counted as blocked rather than waiting, is never failed, and gives no time left. Names still go in, so every file is found by name, and searches work as before. Nothing is deleted to get below the limit. Held work goes on when the limit is removed or raised, when the size is under 95 % of the limit, or when a folder is removed and the space comes back. The size is looked at every 10 seconds while work is held, and the worker sleeps otherwise. A changed file whose text job is held keeps its old text, which is then out of date, the same as with `contents` off. The job replaces it when it runs.

## Documents

PDF, DOCX and PPTX files give text as plain files do, in the same `sections` table. A section belongs to one page, slide or chapter: `page` is the page or slide number, `heading` the slide title or the nearest heading, and `start_line` is empty. A part longer than 32 KiB is cut into several sections with the same page and heading.

**Word and PowerPoint** (`crates/spotcast-core/src/office/`). Both are read from disk with seeking, never extracted, never loaded whole. Each part is read through a counter of its decompressed bytes, because the sizes in the zip headers are not trusted.

- **DOCX.** A section starts at each heading paragraph. A heading is a paragraph whose style has an outline level from 0 to 5, or whose style name is "Title" or "heading 1" to "heading 6". The names are English in every language, so a translated style id still works. A style is also a heading through `basedOn`, with a loop guard. A direct outline level counts too. Text before the first heading has no heading. Tables give one line per row, with cells separated by tabs, and nested tables are included. Tabs and line breaks are kept, and a non-breaking hyphen is `-`. Deleted text and field codes are not read. Of a compatibility choice only the first choice is read, so a text box is not read twice. Footnotes and endnotes come last, under the headings "Footnotes" and "Endnotes". Comments, headers and footers are left out.
- **PPTX.** One section per slide, numbered from `firstSlideNum` in the order of the presentation, not by file name. Hidden slides are counted. The heading is the title placeholder. The text is the title, then the other shapes in document order (groups included, tables with one line per row and tabs between cells), then the speaker notes after a blank line. Slide numbers, dates, headers and footers are left out. SmartArt and charts are not read.
- **Both.** The XML may be UTF-8 or UTF-16, with either the transitional or the strict namespaces. Entities declared in a DTD are not expanded, so a file that uses them is refused as damaged.
- **Limits** (`office::Limits`): at most 20,000 entries, 32 MiB decompressed per part, 128 MiB per document, 32 MiB of text, and XML nested at most 256 deep. A file over a limit is refused, not cut.
- **Errors** never name the file or show its contents. An encrypted file (an OLE container) says the document is protected by a password. A file over a limit says it is too large to read safely. A file that is not a zip, has no main part or has broken XML says it is damaged. Input and output errors are as for text. A permanent error removes the old sections and the content hash, so the old text is not searched, and the job fails.

- A document over 200 MB is found by name only. `TextFormat::of` decides which reader a file gets, from its kind, size and name.
- PDFs have a job kind of their own, `pdf`, because they need a library that may be missing. DOCX and PPTX use `text` jobs. The `contents` setting switches both off, and `status` counts both as text.
- Documents found before Spotcast could read them are queued when the engine starts.
- A document that cannot be read (encrypted, damaged, or over a limit) loses its old text and its job is marked failed, with a reason that does not name the file.

**PDF reading** (decision 14). pdfium is a C++ library, so it never runs inside the engine. For each PDF the engine starts its own program as a child, `spotcastd --read-pdf LIBRARY`, and gives it the path on stdin. The child loads pdfium, prints one JSON line per page and exits.

- The library is downloaded only by `spotcast documents setup` (which also fetches the text model), pinned by size and SHA-256 (`spotcast-models`, `pdfium.rs`). Until it is there, PDF jobs stay queued and blocked, and `status` says how to get it. Other documents are not affected.
- Each line is `{"page":N,"text":"...","scanned":bool}`. A page that cannot be read is empty; a document where every page fails is damaged. The end is `{"done":true}`, or `{"error":"encrypted"|"damaged"|"library"}`. The child never writes to stderr.
- A word split over a line end is joined: pdfium drops the hyphen and marks the break with U+0002, which is removed. Other line ends are kept as they are.
- `scanned` is true when a page has fewer than 16 characters that are not spaces and one picture covers at least half of the page. The pages are saved in `scanned_pages`, and then read by OCR (see Scanned pages).
- Limits per file: 120 seconds from start to exit, 32 MiB of text over all pages, and 8 MiB for one output line. A child that goes over a limit, that prints a line that is not JSON, or that exits without `done`, is killed and reaped, and the file fails with "could not be read safely".
- Errors are the same as for documents: encrypted, damaged and too slow are permanent; a child that cannot start or a library that will not load is temporary.
- The file is hashed by streaming, and if the hash is unchanged nothing runs.

**Scanned pages** (`scanned_pdf.rs`, `scanned.rs`). The OCR of a scanned page of a PDF. It uses the folder's switch for text in pictures and scans (`read_images`), and the `contents` setting, which is the only setting it depends on (not `photos`). It uses the same reader.

- **Queued** when a PDF is read and its folder has the switch on, when the switch is turned on, when a moved PDF is put in a folder that has it on, when a PDF is touched but its contents are unchanged, and at start for pages with no mark or another key. A new reader key queues the failed ones once, as for pictures. Each queueing goes through `scanned::requeue_unread`, which queues one job only when pages are unread and no scanned page job exists in any state, so pages already read are never read again.
- **One page per job**, the lowest page not read with the current key, at priority -4, below everything else. The page is drawn by a child program, `spotcastd --render-pdf-page LIBRARY`, which gets the page number and the path on stdin and prints one header line with the width and height, then the RGB bytes. The longer side is at most 2400 pixels, and the page is never drawn above 200 dpi. The parent checks the size before it allocates, never takes more than 2400 x 2400 x 3 bytes, and kills the child after 30 seconds. The page is then read with the shared reader.
- **Saving.** The check that the job still stands, the removal of the page's old OCR text, the new text with the page number and `ocr = 1`, and the mark of the page are one transaction. Then the job goes back to the queue (`Unfinished`), and the next page runs. After the last page the file is embedded again, once, if its OCR text has no passages yet.
- **Failures.** A page that cannot be drawn, or that the reader fails on, is marked read with no text, so one bad page does not stop the rest. A missing library or reader makes the job wait, blocked, and it is not counted as work left.
- **Changes.** A file whose size or modified time differs from its row is not read: the job ends and the scanner queues the file again. A changed file loses its OCR text and marks with its other text. Switching the folder off removes the OCR text, the marks and the job in one transaction. The embed state is cleared, and the PDF is embedded again, only when OCR sections were actually removed; a PDF with nothing read is left alone. The PDF's own text is never removed by OCR.
- **Order.** OCR text is added after the PDF's own text, so the text of a file is read in page order (`ORDER BY coalesce(page, 0), ord`).
- **Reader.** The OCR reader is one instance shared with the picture jobs (`SharedReader`), loaded for the first read and freed after a minute without reads.
- **Measured** (release, on AC, `scanned_pdf_real`: a 12-page PDF of six English test scans rendered from eval pictures, mixed with six text pages). Drawing a page takes about 0.05 s in a child of about 78 MB. The engine alone peaked at 418 MB, was 56 MB after the reader unloaded, and read the six scans in 29.5 s with a restart, 4.9 s a page. The reader alone takes 4.8 s a page with the engine's allocator setting (decision 11) and 2.6 s without it.

## Passages

A passage is a byte range of one section, short enough for the text model. Passages are never stored as text: `passages` holds `(section_id, ord, start_byte, end_byte)` and the text is sliced from `sections.text` when needed (`passages::text_of`, which returns an error, never a panic, for a range that no longer fits). They are always rebuilt from `sections`, so nothing else must keep them in step. A rewritten section is deleted and inserted again, and `ON DELETE CASCADE` drops its passages and their vectors. Never use `INSERT OR REPLACE` on `sections` or `passages`. `passages::replace` deletes and inserts in the caller's transaction.

The splitter (`crates/spotcast-core/src/passages.rs`) is pure and knows no model. A `TokenCounter` gives the byte range of every token the model would read, and the number of special tokens it adds. `spotcast-models` has `HfTokenCounter` for a `tokenizer.json` (truncation and padding off); the engine adapts it (`passage_tokens`) because the core must not depend on the models crate.

- **Size.** `ChunkConfig` has `max_tokens` 256, `overlap_tokens` 32 and `model_max_tokens` 512. A passage has at most `min(max_tokens, model_max_tokens - overhead - prefix_tokens)` content tokens, where `prefix_tokens` is the room the caller keeps for a heading and a query or passage prefix. So `tokens + prefix + overhead` never exceeds the model limit. Small passages rank sharper; the overlap keeps a sentence cut at an edge whole in one passage. The overlap must be less than half the size.
- **Where to cut.** In the second half of the window, the best of: a blank line, a line end, the end of a sentence (`.` `!` `?` followed by white space, or `。` `！` `？`; not "3.14", an initial or a short form such as "Dr."), any white space. The latest cut of the best kind wins. If the second half has none, the first half is searched. If there is no white space at all (a base64 blob, Chinese without spaces and without full stops), the cut is at a token edge.
- **Overlap.** The next passage starts about `overlap_tokens` before the end of the last, moved forward to a word start, and never more than half way back, so each passage brings new text. A passage inside the one before is dropped.
- **No loss.** A passage is trimmed of white space. Every byte that is not white space is in at least one passage, and white space only text gives none. This is tested with random and awkward text (Chinese, emoji, combining marks, Windows line ends, long lines, only punctuation, 2 MB).
- **The tokenizer library gives no offsets**, so `HfTokenCounter` cuts the text into pieces no tokenizer joins (a run of letters and digits, a punctuation mark, a Chinese character, an emoji with its modifiers), tokenizes each piece, and spreads its token count over its characters. The total is exact for WordPiece and may be a little high for SentencePiece; ranges inside a multi-token piece are approximate.
- **Speed.** The counter is called once per section. Measured in a release build, with a WordPiece tokenizer: counting 32 KiB takes about 3 ms and 2 MiB about 160 ms. Cutting 659,000 tokens (2 MiB) into 2,996 passages takes about 4 ms on top.

## Embedding passages

Passage vectors make meaning search possible (see Searching).

- **Model.** The engine uses all-MiniLM-L6-v2 at int8 (decision 15), with the key `minilm-l6/int8/v1` (`passage_model.rs`). Passages are embedded one per call to the encoder, which is batch size 1: the benchmark found it the fastest, and an int8 vector then does not depend on the passages next to it. The model's files are downloaded by `spotcast documents setup`, about 24 MB.
- **Keys.** A passage model has a key, such as `minilm-l6/int8/v1`. A new model, or a new way of cutting, gets a new key. A file's passages were cut for one key, so an index holds the vectors of its own key only. When the key changes, each file is cut and embedded again, and the old passages go with their vectors.
- **Jobs.** An embed job is one file, with priority -2, below text and photos. Text that is stored with sections queues one. An unchanged hash changes nothing. A file that is emptied, cleared, or removed loses its row, passages, vectors and job (`embed::forget` is called wherever sections are deleted). At start, files with text and no finished passages for the key get a job, unless they already have one in any state.
- **OCR text needs words.** Text read from a picture or a scanned page (a section with `ocr` = 1, and every section of an image file) gets passages only if it has at least three words of three letters or more (`embed::enough_ocr_words`, `OCR_MIN_WORDS`, `OCR_MIN_LETTERS`). Words are runs of Unicode letters. Stray labels such as "A" or "8037 8037" get no passages, and their file is done with nothing to embed, so nothing is retried or waits in `status`. The reason is measured: over 943 short queries, a picture with 0 or 1 such words was right 2% of the time (chance 1.4%), 3 words 6%, 4 words 13%. Keyword search is not changed: it reads the section text itself, so "STOP" is still found by its word. Text of documents is not changed.
- **Migration 0008.** Indexes made before this rule had passages for such labels, so the migration clears the embed state and the passages (and so the vectors) of image files and of files with `ocr` = 1 sections. Their passages are cut again by the embed job at the next start, as for any missing work (`enqueue_missing`). No other file is touched.
- **A run.** The model loads for the first run that needs it, and is freed after a minute idle, as for photos.
  1. If the file has no row for the key, its sections are split with the default `ChunkConfig`. The passages and the row (not done) are saved in one transaction, but only if the file's sections still have the same ids. A heading is counted in the room kept for each passage: its first 32 tokens and a line end.
  2. The file's passages without a vector are embedded in slices of 16, in id order, each slice in its own transaction and only for passages that still exist. A passage that fails is skipped for the rest of the run, so the other passages of the file are still saved. A later run tries it again.
  3. After 2 seconds of work with passages left, the run stops with `Unfinished`, but only after it has saved a new vector. So every run makes progress, and the next one continues without cutting or embedding again.
  4. When none are left, the row is marked done. If some passages failed and none are left, the job fails with the permanent error; the vectors of the others stay.
- **Length.** The splitter's token counts are estimates inside a word. Each passage is then counted exactly by the model. A passage with more than 256 content tokens is split again with half the size, down to 16 tokens. Text is never cut silently: a passage that is still too long fails the file.
- **Failures.** A slice that fails is tried one passage at a time. A passage that fails alone is a permanent error for that passage, and the others are saved. A vector the model gives as zero or as not finite counts the same way. A failed model load is temporary. Errors never contain text or file names. A failed embed job is not counted in `failed` or listed by `failures`. It is counted as `meaning.failed` instead, so the user sees it. `retry_failed` queues it again.
- **Missing model.** Jobs wait, blocked, and are not counted as text left. `status` says `meaning.model` is `missing`, and the hint is `spotcast documents setup`. `check_models` starts them.
- **Index.** `PassageIndex` keeps the vectors of its key in memory. Before a search, rows with a higher `seq` are read. Hits are grouped by file in memory, and only the best passage of each file is checked against the database, by passage and `seq`. If it is gone, it is forgotten and the search is repeated. A search returns at most `limit` files, each once with its best passage. It asks for more passages until enough files are found, so one long file cannot push others out. Files that are removed are freed from memory.
- **Settings.** `contents` off stops embed jobs too.

## Photos

Photos can be found by a description. The photo model turns a picture into a vector, the text model turns a query into one, and the closest vectors win. Both are halves of SigLIP2 (decision 10).

**Models.** The engine never downloads anything. If the model files are missing, photos are still listed by name, their jobs wait without counting as work that is left, and `status` says how to get the files: `spotcast photos setup`.

**Which files.** JPEG, PNG, WebP, GIF (first frame) and BMP, chosen by extension and only if the contents may be read. Other picture formats are found by name only. A picture whose longer side is under 128 pixels is most likely an icon. Its size is stored, but it gets no vector or thumbnail.

**Photo jobs**

- They have a lower priority than text jobs, so text is searchable first.
- The file is hashed first. If the hash is unchanged and this model's vector exists, nothing else happens, so a photo that was only touched is never processed again.
- Otherwise it is decoded with its EXIF rotation applied. The size, a thumbnail (JPEG, longer side at most 256 pixels) and the vector are saved in one transaction.
- If the photo can no longer be decoded, its old data is removed and the job is marked failed.
- The model runs on a quarter of the CPU threads, at most 4, so the computer stays usable. It is loaded for the first photo and unloaded after a minute without one.
- When the engine starts, photos that have no vector for the current model are queued. This covers databases from older versions and a change of model.

**Vectors.** Stored as 8-bit integers with one scale per vector. `image_vectors.seq` only ever goes up, and a changed photo gets a new one. Thumbnails are in the database too, so removing a file removes every trace of it.

**Searching photos**

- Vectors are kept in memory and compared with the query directly. Before each search, rows with a higher `seq` than the last one seen are read.
- Every hit is checked against the database, by file and `seq`, before it is shown. A photo that was deleted or replaced is dropped and the next best one takes its place.
- Photos below a minimum score (0.09, decision 12) are left out, so a search with no good match shows none. At most 24 photos are shown.
- Text that is not a description does not look for photos: text with no letter, text shorter than 3 characters, and any word that looks like a file name, path, option or identifier (a dot, slash, backslash, underscore, `=` or `::` before a letter or digit, as in `setup.exe`, `src/main`, `grep_regex`, `.env`; or a word that starts with `-` or `--` and a letter). A full stop or comma at the end of a word, hyphens inside words and apostrophes are fine.
- A search sends names first. When photos will follow, the merged list of files (see Searching) is sent next (`complete` false), then everything with `complete` true. If the model is not installed or no photo has a vector, the list of files is already complete. If the model fails, the last reply has no photos, `status` lists a problem and the search does not fail. Nothing waits for the photo model: photos are last.
- Photos are a list of their own in the results, beside names and contents. The scores cannot be compared, and a common word would otherwise push every photo out of the list.
- The text model is loaded by the first search, or by a `warm_up` message when the launcher opens, and unloaded after 10 minutes without a search. Names and contents never wait for it.
- `warm_up` starts loading the text model and replies `done` at once. A search with `photos: false` leaves photos out.
- `similar` finds photos like one photo. The photo's stored vector is the query, so no model is loaded, and the photo itself is never in the list. The file must be in a searched folder, be a photo Spotcast reads, be indexed and not be an icon, and otherwise the reply says which. Its minimum score is set from measurements, because picture-to-picture scores are on another scale than text-to-picture ones.

## Text in pictures

Text in a picture (a screenshot, a scan, a photo of a page) can be searched like the text of a file. It is opt-in per folder and off by default, also for folders that were added before this version. The reader is PP-OCRv6 small (ONNX, engine key `ppocrv6-small/v1`), installed with `spotcast ocr setup` (about 31 MB). Until it is installed, the pictures wait.

- **Storage.** The text read goes into `sections`, the same table as the text of a file, so keyword and meaning search need no change. A picture found by its text is an ordinary `contents` result with kind `image`. Its preview is still the picture. The content hash of `files` belongs to the photo job and is never used here. `image_text` keeps one row per picture: the reader's key and the hash of the contents it was read from. A row exists even when no text was found.
- **Reader.** `OcrSource` in `image_text.rs` looks for the installed files in the model folder, never downloads, and loads the reader with the photo model's thread count. The ONNX memory arena is off for it (see `eval/reports/2026-12-22-ocr.md`). With the engine's allocator setting, the reader takes about 56 s for 15 screens; the benchmark program, which does not set it, is faster (see the report's "Speed in the engine" section). In the benchmark the peak was 487 MiB and the resident size about 150 MiB while reading; the real-picture test (`tests/real_image_text.rs`, release build, one process) measured 74 MB after reading 20 pictures and 39 MB after unloading. Of 17 pictures with a distinctive word of their ground truth, 14 were found by that word: all 10 screens, and 4 of 7 photos. The three misses were photos (`boliden`, `brewing`, `aastralmedia`).
- **Switching on** queues the pictures of the folder, and the engine queues the missing ones at start. Scanned pages of PDFs in the folder are queued the same way (see Scanned pages). A picture with a row for the current key, or with a job in any state, is left alone. So a restart does not retry a picture that failed. A new reader key queues the pictures again, and the failed ones too, once.
- **Switching off** removes, in one transaction, the text, the rows, the embed state and the jobs of the pictures of that folder. A job that finishes later finds no job and drops its result. Setting the value a folder already has does nothing.
- **Job.** `image_text`, with priority -3, below text, photos and meaning. One picture per job. The picture is hashed; if the hash has a row for this key, nothing else happens. A picture whose longer side is under 128 pixels gets a row and no text. A picture that cannot be decoded loses its old text and gets a row with no text; the photo job reports it. The reader loads for the first picture that needs it and is freed after a minute idle.
- **Errors.** A reader that is not installed makes its jobs wait, blocked, and they are not counted as work left. A load that fails is temporary. A reader that fails on a picture is permanent: the picture's old text is removed, since it no longer fits the file, and the job fails. A panic in the reader counts the same way, and the reader is loaded again for the next picture. A picture too large to read (over 512 MiB, or too large to decode safely) loses its old text and its row, and its job finishes without an error, since the photo job reports that file already. Such a picture has no row, so it is tried again once per engine start, not on every scan. A picture that cannot be read for lack of permission keeps its text, since it is not known to have changed, but loses its row, so the next change or start reads it again. Messages never contain the text read or the path.
- **Scanning.** A new picture in a folder that has it on gets a job. A picture that is changed gets a job too, but keeps its text until the job decides, so a picture that was only touched is not read again. A picture that is renamed or moved keeps its text. A picture that stops being a picture (renamed to `.txt` or `.xyz`) loses its text, its row and its job.
- **Settings.** `photos` off, or `contents` off, switches the kind off, and its jobs wait without being counted.

## Searching

- **Names** are kept in memory. The order is: exact name, name starts with the query, a word in the name starts with it, name contains it, fuzzy match, then spelling mistakes. Spelling is checked only for queries of 4 letters or more. Files the user opened move up within their tier, by score (see Usage).
- **Keywords** use SQLite FTS5. Every word must appear in the same section, and the last word also matches as a prefix. `snake_case` and `AB-1234` are searched as neighbouring parts. Text in quotes must match exactly, ignoring only case and the amount of white space.
- **Meaning.** The query is embedded with the text model of the passages (MiniLM, in its query role) and compared with every passage vector. Each file counts once, with its best passage, and at most 20 files are found. A passage needs a score of 0.30 (decision 16), so a search with no good match shows none. Meaning is searched only if the text may be a description (the rule for photos above), has no double quote (quotes mean "this exact text"), the model is installed and there are passage vectors. Filters narrow it like the rest.
- A newer query from the same client cancels the older one.

**One list** (`crates/spotcast-engine/src/merge.rs`)

1. Name matches of the tiers exact, start, word start and contains, in the order of the names search. So an exact name is always on top.
2. Everything else, by reciprocal rank fusion: the score of a file is the sum of 1/(60 + rank) over three lists, keyword hits, meaning hits and weak name matches (path, fuzzy, spelling). The files of part 1 are not in these lists. Keyword and meaning ranks start at 1. The ranks of the weak names continue after the keyword hits: with K keyword hits, weak name i has rank K + i. Equal scores are ordered by keyword rank, then name rank, then meaning rank, then path.

A file appears once. Its `reason` says why: the name reasons as before, `contents` for a file found by keyword (also if meaning found it too, because its snippet shows the matched words), and `meaning` for a file found only by meaning. A weak name match that meaning also found keeps its name reason. The CLI and the launcher show `meaning` as "Similar meaning". A client that gets a reason it does not know still shows the result.

The snippet of a `meaning` hit is one line of its best passage, with no highlights: the first line with at least four words, or else the first that is not blank. It is cut at a word at about 160 characters, with "…" where it was cut, also where the passage starts or ends inside the line. `line` is the line of that text, and `page` and `heading` are those of the passage.

So with no keyword hits a mistyped name stays on top, and weak names never push in among the files that have the words typed. Without meaning hits (no model, quotes, a file name), the list differs from the one before meaning search in one way only: a file that is both a keyword hit and a weak name match moves up.

**Pictures found both ways** (`merge_with_visual`). The photos are a list of their own, as before, but a picture that the text lists found (its name, its contents, its meaning) and that also looks like the query is in the results, not in `photos`. It is sent once, with `score` (how well it looks) and `also`, the other ways it was found, the look last. Its place in the look list is a fourth list in the fusion, so it ranks above the same picture found one way. The look list is taken before anything is removed from it, and the cut to `limit` comes after the fusion: a picture that the cut takes out of the results is still in `photos`, if it looks like the query. A picture that only looks like the query is never in the results. Good name matches keep their places and only get `also`. Only files of kind image take part, so a scanned PDF never does. `also` is left out when empty, and a client that gets a reason it does not know reads it as `unknown`. With no picture found both ways, the results and the partial replies are exactly those above.

**Order of replies.** Names come at once. If the text model is loaded, meaning takes a few milliseconds and is in the next list that is sent, so the list does not reorder in front of the user. If it has to load, names with contents are sent first and the fused list later. The launcher keeps the rows it shows where they are and adds new ones at the end, so after such a cold start the files found by meaning stand last, and the selected row stays on the same file.

- The query model for meaning is loaded by the first search that needs it, or by `warm_up`, and unloaded after 10 minutes without a search. It is separate from the one the embed job uses. If it cannot be loaded or run, the search works without it and `status` lists a problem.

**Filters** (`crates/spotcast-core/src/filters.rs`)

- `type:`, `is:`, `in:` and `modified:` are taken out of the query before anything is searched. A word that is not a valid filter stays in the text exactly as typed.
- Several `type:` filters mean any of them. Each `in:` and each `modified:` must match. A file is never inside itself.
- Dates are turned into time ranges once per search, by SQLite and in local time. Matching then needs no database.
- Filters are applied before the limit, in names, keywords, meaning and photos. The cap on ranked sections counts only the sections that pass.
- A query with filters and no words gives the newest matching names, in one complete reply with the reason `filter`. No photos are looked for when no picture can pass.
- A photo found through the filters is checked against them again, after the database check.

**Applications** (`crates/spotcast-core/src/apps.rs`, `crates/spotcast-engine/src/apps.rs`)

- The list comes from the desktop entries of the platform (`spotcast-platform`). Hidden and `NoDisplay` entries, entries for other desktops and entries whose `TryExec` is missing are not listed.
- A search finds apps only if its request has `apps: true` and the query has no filter. At most 8 apps are sent, in every reply of that search, from the first.
- Names use the same tiers as files, except that fuzzy matching needs 3 characters or more. A match on the generic name or a keyword comes after word-start name matches and has no highlight.
- Within a tier apps are ordered by usage, then match score, then name, then id. A blank query gives apps by usage, then name.
- The list is read at start, on `warm_up`, and by a search with `apps: true` when the list is more than 10 seconds old. Reads run in the background, one at a time, and a search never waits for one.

**Usage**

- Each open adds 1 to a score, which halves every 14 days. The score is kept with the time it was made, so it is worked out when read.
- At most 2,000 rows per kind. When a record makes more, the lowest current scores are dropped.
- Usage is loaded at start and kept in memory, and each record is written to the database at once.

## Broken and hostile files

Every reader of a file has limits, and a file that breaks one is refused. For a document, its old text is removed and its job fails, as for a damaged file. No reader blocks, and no reader keeps more than the limits allow. The fuzz harnesses (`fuzz_office`, `fuzz_pictures`, `fuzz_pdfs`) and the hand-made files (`hostile_office`, `hostile_pictures`, `hostile_pdfs`, `hostile_folders`) check this, with seeds that repeat (`SPOTCAST_FUZZ_SEED`, `SPOTCAST_FUZZ_CASES`, `SPOTCAST_FUZZ_START`).

| Reader | Limit | Value | When it is reached |
|---|---|---|---|
| Plain text | File size read | 2 MiB (`MAX_TEXT_BYTES`) | Not read; old text removed |
| Plain text | Section | 32 KiB (`SECTION_BYTES`) | Cut at a line end or a space |
| DOCX, PPTX | Zip entries | 20,000 | Refused as too large |
| DOCX, PPTX | Decompressed bytes | 32 MiB a part, 128 MiB a document | Refused as too large |
| DOCX, PPTX | Text read | 32 MiB | Refused as too large |
| DOCX, PPTX | XML nesting | 256 | Refused as damaged |
| Pictures and previews | File size read | 256 MiB (`MAX_FILE_BYTES`) | Refused as too large |
| Pictures and previews | Decoded picture, with its 8-bit copy | 640 MiB (`MAX_ALLOC`), at most 30,000 px a side | Refused before it is allocated, if the picture or its conversion would not fit |
| Pictures and previews | Quarter turn (EXIF 5 to 8) | a second copy must fit in the 640 MiB | Otherwise the picture is halved (2 x 2 average) first; the size shown is still the original's |
| Pictures and previews | JPEG work | scans times pixels, at most 8 x 10^9 | Refused: too many scans |
| Pictures and previews | Progressive JPEG | at most 100 megapixels | Refused: too large |
| PDF child | Time for one file | 120 s | Child killed; file fails |
| PDF child | Time for one page render | 30 s | Child killed; page has no text |
| PDF child | Memory (address space) | 1 GiB, set by the child first thing (Linux) | Allocation fails; child dies, file fails |
| PDF child | Core dump | none: the child is made not dumpable first (Linux) | A crash leaves no dump of the file's contents |
| PDF child | Output line | 8 MiB | Child killed |
| PDF child | Text of one file | 32 MiB | Child killed |

Named pipes, sockets and devices are never read. The files are opened without blocking (`spotcast-platform`, `regular::open_regular`), and the open file must be a regular file. This matters when a file is replaced after the scan. The jobs are tested end to end for this: a text file, a PDF and a picture replaced by a pipe after the scan end their jobs, lose their old text, and the next file is read.

A folder whose `.gitignore`, `.ignore` or `.git/info/exclude` is not a regular file (and not a folder) is not entered by the scan. Its entries, and the entries below it, are kept as they were. A `.gitignore` that is a folder is ignored as before.

**Budget for one picture.** The file bytes and the decoded picture are held together: at most 256 MiB and 640 MiB, so under 1 GiB. The picture is decoded into its own format, then converted to 8-bit RGB, which needs a copy while the original is held; so a 16-bit picture is refused before decoding when its picture and its 8-bit copy would not fit together in 640 MiB (about 74 megapixels for RGB16, 55 for RGBA16). Stored and shown sizes are always the original's, after rotation, and the pixels may be half-size only when a quarter turn would need a second copy that does not fit.

Measured (release, one process per row, so that each peak is its own; "peak rise" is the rise of the process's peak memory over the memory before the decode, including the file bytes; from a run on the development laptop):

| Picture (each in its own process) | Size reported | Time | Peak rise |
|---|---|---|---|
| 200 MP baseline JPEG, orientation 1 (25 MB file) | 17320 x 11547 | 0.45 s | 625 MiB |
| 200 MP baseline JPEG, orientation 6 (picture halved first) | 11547 x 17320 | 0.79 s | 625 MiB |
| 100 MP RGBA PNG, 8 bits | 10000 x 10000 | 0.34 s | 382 MiB |
| 16-bit RGB PNG at the limit (74.0 MP) | 8600 x 8600 | 0.51 s | 635 MiB |
| 16-bit RGBA PNG at the limit (54.8 MP) | 7400 x 7400 | 0.73 s | 627 MiB |
| Progressive 99 MP JPEG, orientation 6 | 9000 x 11000 | 0.96 s | 583 MiB |

Before the halving, a 200 MP JPEG with orientation 6 made a second full copy and was not measured at that size; a progressive JPEG over 100 megapixels is refused, as it peaked at 1.2 GB for 200 MP. The 200 MP orientation 6 row was measured after the halved buffer was shrunk to its size (before that, 742 MiB).

**Fuzz results** (release, seed 0x5EED2026, one run): 100,000 cases each for plain text, DOCX and PPTX, and for pictures; 5,000 PDFs. The worst case took 42 ms for text, 32 ms for PPTX, 19 ms for DOCX and 8 ms for pictures. No case aborted, hung or was slower than 10 s. Of the first 3,000 picture cases, about 28% decoded. PDFs: 3,506 read, 1,494 refused, none crashed or hung; the worst child took 0.16 s.

## Messages

One JSON object per line over a local socket that only the current user can open.

- `settings` replies `settings` with the settings. `change_settings` takes any of `contents`, `photos`, `battery` and `excluded` (the whole new list), changes only those, and replies `settings` with the result. A bad battery value, a relative or `..` path, a path outside the chosen folders, or a chosen folder itself replies `invalid`, and nothing changes.
- `settings` has `max_index_mb` when there is a limit, in megabytes. It is left out when there is none. `change_settings` takes `max_index_mb` as a number of megabytes (at least 100), or `null` for no limit, and a smaller number replies `invalid` and changes nothing.
- `status` has `index` with `bytes` (the space in use), `limit` in bytes (left out when there is none) and `full` (true while work is held at the limit). When it is full, `problems` has one sentence that gives the limit in megabytes, and the footer says the index is full. Older engines send no `index`, and older clients ignore it.
- `status` has `progress` with `text` and `photos`, each with `done`, `left` and `seconds_left` (left out when not known). An engine that does not send it still parses.
- `status` has `pdf` with `waiting` (PDF jobs queued, including blocked ones) and `library` (`ready` or `missing`). An engine that does not send it still parses.
- `status` has `meaning` with `waiting` (embed jobs queued, including blocked ones), `failed` (embed jobs that failed) and `model` (`ready` or `missing`). `waiting` and `failed` are 0 while `contents` is off. An engine that does not send it still parses.
- `set_folder` (`path`, `read_images`) switches text in the pictures of a chosen folder on or off and replies `folder`. A relative path replies `invalid`, and a folder that was not added replies `not_found`. Each folder in `folders` and in the `folder` reply has `read_images`, false when an older engine does not send it.
- `status` has `image_text` with `waiting` (picture text jobs, counted while photos and contents are on, plus scanned page jobs, counted while contents are on; both include ones waiting for the reader), `folders` (how many folders have it switched on) and `model` (`ready` or `missing`). When a folder is on and the reader is missing, `problems` says to run `spotcast ocr setup`. An engine that does not send it still parses.
- `search` takes `apps` (default false, left out when false). When true, `results` carries `apps`, left out when empty.
- A result from a document carries `page` (the slide number for a presentation) and `heading` (the slide title or the nearest heading), each left out when not known. Engines before the heading was added send no `heading`, and clients must cope with that.
- `used` with `kind` `app` (key: an app id) or `file` (key: an indexed path) records an open and replies `done`. An unknown key replies `not_found`, and an unknown kind `invalid`.
- `warm_up` also starts a background reload of the applications. A lock file ensures one engine at a time. Whoever holds the lock may safely replace a leftover socket. A malformed message gets an error reply and the connection stays open.

`resolve` (file id and path) checks a result before an action such as open or reveal runs on it. The engine answers with the file's id, path, kind and `exists` only if the database has a file with that id stored at exactly that path, inside a chosen folder. Any other pair gets `not_found`: a path outside the chosen folders, a path with `..`, a removed folder, or an id that belongs to another path. Stored paths are compared exactly and no links are followed. `exists` is checked without following links, so a missing file is still answered, and the launcher can say so. Chosen folders are kept apart from files, so they never appear as results and cannot be resolved.

`thumbnail` (file id and path, same check as `resolve`) replies with the stored thumbnail as a base64 JPEG, or `not_found` if the photo has none.

`preview` (file id, path, optional `line`, `page` and `max_px`) replies with what the preview pane shows, as `preview`. For a PDF, presentation or document, `page` starts the stored text at that page or slide, and sections of different pages are separated by a blank line. Such text has no line numbers, and the first line is always 1. Plain text uses `line`. Its `content` is one of:

- `text`: from the stored sections, never from disk. At most 16 KiB, cut on a character boundary, with `first_line` (1-based) and `truncated`. With `line`, the text starts at most 5 lines before it, and later if the line would not fit in 16 KiB. Lines are counted as search counts them, so a `line` from a search result fits. Text of a file whose text job is waiting or running says the text has not been read yet. Only text, markdown and code files have text.
- `image`: a photo decoded from disk with its EXIF rotation, longer side at most `max_px` (default 800, from 64 to 1600, otherwise `invalid`), never enlarged, as a base64 JPEG. `width` and `height` are the original's, after rotation. Only the photo rules apply: picture formats read by contents, and no file whose contents may not be read. The file is read only if it is still a regular file, not a link that replaced it. At most two photos are decoded at once in the engine; others wait. If the photo cannot be shown, its stored thumbnail is used, at its stored size.
- `none` with a `reason` sentence: no preview for this kind of file, contents never read, no longer on disk, or cannot be shown.

`exists` says whether the file is on disk, as for `resolve`. `size` and `modified` are what the index knows.

Connections: a connection answers its requests one after another. A photo decode, or a long `preview`, delays the later requests on the same connection, including searches. Other connections are not affected. The launcher should therefore open a separate connection for previews and thumbnails.
