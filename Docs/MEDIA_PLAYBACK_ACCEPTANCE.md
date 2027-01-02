# Desktop playback and split-upload acceptance

Desktop media opens in one reusable, non-modal native window. The window mounts
the player and preferences without starting another login or transfer engine.
Drive remains available for browsing, search, uploads and downloads. Closing
the player pauses its logical timeline and waits for its final position save
before destroying the native window. Unavailable persistence has a two-second
deadline so the window can still close. Repeated close requests share the same
operation. Changing accounts invalidates the window.

Ordinary and split media share controls for seeking, volume, speed and playback
history. Split positions use the combined timeline. Missing segment durations
are discovered through media metadata before restoring a global position. The
cinema layout has a 48-pixel title bar and a compact control area over a bottom
gradient, chapter start times and buffered ranges. Normal playback has no
persistent next-part warning. Player controls retain their dark appearance when
Drive uses the light theme, and keyboard focus remains visible without a mouse
focus frame. Local player actions and completion are in More; playback errors
also offer local-player handoff directly. Bookmarks, queue and the sleep timer
remain available in a separate details panel. Idle controls hide only during
playback, and stay available for paused/error states, keyboard focus and menus.
Playback failures are visible and use a bounded retry budget. Ordinary media
retains the existing compatibility remux/transcode service; split media can use
the unified HLS session or direct segment fallback.

The unified VOD HLS session reads MP4 indexes with finite HTTP ranges and uses
FFmpeg stream-copy to prepare requested keyframe-aligned TS fragments. It does
not require a complete source part or movie cache before playback. This first
version supports indexed H.264 MP4 with compatible AAC/MP3 audio tracks. Extra
video, subtitles/data tracks, unsupported codecs and unindexed formats fall back
explicitly rather than dropping tracks. The player uses a bounded forward and
back buffer. Finished native fragments have a 32 MiB per-session cache, at most
four sessions, and a single low-priority prefetch. Closing, account replacement
and cache clearing revoke selected sessions and stop/reap active helpers.

HLS prepares a separate candidate while the current direct source continues to
play. The candidate must have playable bytes at the current global position
before taking over. A small audio priming offset is resolved by seeking to the
actual first buffered sample; gaps are not reported as playable. Failed manifests
without parsed levels reopen the bounded native session instead of waiting on a
level that does not exist. Two automatic session retries are allowed; sustained
playback resets the retry budget, and manual Retry can open HLS again. HLS failure
retains the last frame until the direct fallback is ready.

The direct fallback retains current and next media nodes across segment changes,
plus one paused previous node when the next source has not decoded its first frame.
Preparation starts 45–180 seconds before the end according to bitrate, measured
Range throughput and playback speed. Supported next MP4s use finite MSE reads,
with a 12-second target increasing to 30 seconds at higher playback rates and a
16–32 MiB background byte ceiling. Metadata and media reads use at most 512 KiB
per request and yield when the current source needs bytes. Range identity and
length remain checked; network retries and no-progress deadlines stay bounded.
Metadata probing is separate and never claims playback readiness.
Pause, seeking, speed and volume remain part of the logical movie session. Only
the last segment ending marks the movie complete; ordinary failures never skip
unplayed content.

New plaintext video uploads default to media when no explicit preference exists.
An existing explicit file preference remains valid. Each newly split upload uses
Original name - 001 of 002.mp4 consistently, adds a stable group marker and
retains its confirmed logical-file receipt after splitter staging is removed.
Old _001_of_002.mp4 names are recognized in both inventory and library paging.
A same-album original filename can identify the otherwise unnumbered first
segment. Missing parts, duplicate indices and unrelated names remain separate.
For old files with unrelated names, select the segments in their folder, choose
**Combine split video in Drive**, review/reorder the list and apply. This local
grouping preserves the remote messages. Canceling inspection does not apply a
manual group. Telegram file references preserve their original document
attributes; they do not add missing video attributes without another upload.

Upload/download rates remain visible at zero, use recent byte deltas and expire
during idle network periods. Reconsumed resume prefixes do not add new traffic.
The completed worker removes its cancellation marker before another worker can
claim the same durable ID, including pauses during media preparation.

Upload split storage is configured under Settings > General > Storage. The
selected folder, cache ceiling and free-space reserve stay on this device.
Existing uploads retain their recorded staging root after the preference changes;
known old roots remain available for recovery and cleanup. Admission aggregates
occupied payload and outstanding reservations across roots on the same physical
volume and refuses insufficient capacity before generating media. The writer
continues checking physical free space while FFmpeg is running.

New ordinary media uploads persist a keyframe and packet plan before producing
payload. Each part is remuxed and independently checked against the planned
packet counts and hashes, uploaded, recorded, then released. The source and
publication receipts remain intact. A failed or cancelled upload releases
regenerable payload after its helper has exited; restarting uploads only missing
documents and preserves confirmed message batches. An uncertain publication is
reconciled against Telegram messages before another submission. Legacy receipts
without a reproducible plan and missing or changed source files are retained.
Deletion failures create durable cleanup requests retried at startup and during
maintenance; confirmed publication status cannot be downgraded by later cleanup.

VLC, mpv and PotPlayer can receive selected ordinary media through a private
loopback capability. A new successful handoff revokes the previous external
session without closing an independent internal player. Access is restricted to
the selected account, folder and documents; protected media requires the
existing permitted local export, and its decryption credential is not handed to
an external player.

The default multi-part external opening does not wait for HLS
preparation or a virtual movie index. The Rust command validates the selected
account, folder, ordered message IDs, document identities and position hints.
It prefers the internal player's detected durations and captured part/local
position. Without those hints, a nonzero resume probes only the MP4 metadata
needed to locate the target; starting at zero requires no duration probe. A
position exactly at a boundary selects the next part at local zero. Only the selected playback
documents are authorized, and each later request still checks the real document
identity, size, account and source replacement. The front end captures the
global position when the action is invoked; a fresh request is a new selection.

mpv and VLC receive a plain loopback UTF-8 M3U playlist containing the original
MP4 `/stream` entries from the target part onward. Each title contains a
sanitized filename and its original part number. Their in-part start flags are
`--start=` and `--start-time=`. The playlist route ends in `index.m3u` and serves
`audio/x-mpegurl; charset=utf-8`.

PotPlayer receives all remaining parts in the same playlist when starting at a
part boundary. For a nonzero in-part resume, the first dispatch opens the target
MP4 with `/seek=hh:mm:ss.mmm` and `/current`. The next dispatch appends the
remaining playlist with `/current /add`. A native dispatch lock orders the
initial open, append and retained-session replacement. One account-bound ticket
covers the selected remainder, with each document identity checked at HTTP
access. External stream modes are `auto`, `direct` and `full`. Independent
internal HLS sessions have their own access and lifecycle.

The explicit **Open as full movie** action (`streamMode=full`) builds and opens
a virtual movie. The default `auto` entry selects the remaining parts. Before
dispatch, the full-movie action reports preparation stage and source-part
progress, can be cancelled, and returns a localized reason with **Play remaining
parts** and **Download, combine and play** recovery actions. Preparation
failures require an explicit recovery action. Cancellation, account change,
access refusal and player startup errors terminate the active request. A fresh
action captures the source selection and position again.

Full-movie playback supports non-fragmented MP4 produced by the current upload
splitter. It supports one H.264 video track (including B frames) and one or more
AAC audio tracks, with either a head or trailing `moov`, consistent codec configuration and supported
edit-list structure. Valid top-level `udta` and UUID metadata boxes are skipped
while their declared bounds remain checked. Every AAC track is preserved.
Fragmented MP4, multiple
video tracks, subtitle/data tracks, other codecs, mismatched codec
configuration, unsupported edit/timestamp structure, truncated or overflowing
containers, more than 64 parts and virtual totals above 64 GiB are refused with
an explicit reason and never publish a URL. The first version accepts only the
source layouts it can map with checked 64-bit arithmetic; it does not silently
drop unsupported tracks. Passing validation emits an immutable `ftyp + moov +
mdat` byte map whose `mvhd`, `mdhd` and `tkhd` timelines cover the parts; large
offsets switch to `co64` and extended-size `mdat` as required. Building reads
only the metadata ranges needed for validation and never downloads a complete
part or materializes a complete merged movie.

The virtual route serves `video/mp4` with accurate length and range headers for
GET and HEAD, including full, bounded, open-ended, suffix and unsatisfiable
requests; HEAD performs authorization and returns no media payload. A response
reserves and accounts its bytes once, and source reads stop on client
disconnect, account invalidation or upstream failure. Index and session caches
are process-local and bounded, keyed by account, folder, ordered messages,
document ID, source length and index version. Concurrent requests share one
build; cancelling one waiter does not abort another waiter, while cancelling
the last waiter, timeout, cache clear or account replacement prevents a partial
or stale result from being published. Session URLs are checked against the
current account and source identity on every request. The structured virtual
errors are `VIRTUAL_FRAGMENTED`, `VIRTUAL_TRACKS_UNSUPPORTED`,
`VIRTUAL_CODEC_UNSUPPORTED`, `VIRTUAL_CONFIG_MISMATCH`,
`VIRTUAL_STRUCTURE_UNSUPPORTED`, `VIRTUAL_TOO_LARGE`, `VIRTUAL_TIMEOUT`,
`VIRTUAL_SOURCE_CHANGED`, `VIRTUAL_UNAVAILABLE` and `VIRTUAL_BUSY`.

Online handoff carries the global position using the selected player's startup
arguments. **Download, combine and play** (`mode=download-player`) checks the
selected executable and FFmpeg availability before downloading the parts,
combines them with stream copy, validates the produced local artifact, and
launches the selected player at the requested global position. The ordinary
single-file **Download and open with default player** action uses
`mode=download`. The system default player displays a resume-time hint.
Preparation shows its current stage and source-part count and can be cancelled,
including cancellation that reaches the native boundary before registration.
Those early cancellations are account/root/request scoped, expire after fifteen
seconds and use a bounded 64-entry in-memory registry.
It needs enough disk/cache capacity. Temporary combined outputs use private
staging and the existing stale-artifact cleanup. Online dispatch preserves the
internal player's playback intent until the user pauses it. Download/default-player
dispatch pauses the internal player after success; preparation or startup failures preserve its position
and playback intent. Structured error codes identify path, stream, cache,
access and startup failures. Virtual index diagnostics record the
container/track/merge stage, part number and timeline values without filenames
or capability URLs.

Startup observes the owned child for 600 ms and reports a nonzero early exit.
A successful process launch or delegation to an existing instance is not evidence
of actual decoding. mpv and VLC startup arguments have documented formats;
PotPlayer's `/seek` and `/current` arguments were exercised on the installed
26.10.21.0 64-bit build with synthetic production split parts; visual first
frame, displayed duration, actual seeking position and audio-track switching
cannot be established without screen observation and remain part of the
reporter's original-movie acceptance. Explicit cache clearing or a long pause
may invalidate an external session.

Browser E2Es exercise real Chromium decoding, separate windows, continued Drive
navigation, automatic segment advancement, global seeking/history, visible media
errors, menu viewport bounds, light-theme control styling, pointer/keyboard focus,
delayed and failed HLS candidates, high-bitrate MP4 with trailing indexes, retained
last frames, local handoff position and cancellation, upload intent and
continuously visible transfer rates. The local-player journeys also cover the
explicit full-movie request, part progress, cancellation, filtered events,
localized rejection reasons, current-part direct recovery, download recovery
and the Drive context-menu entry without opening an internal popup. Native E2Es
exercise the real durable queue, SQLite state, cancellation, FFmpeg/FFprobe
splitting and merging, inventory/listing and an external opening child. New HLS
and virtual-movie journeys compare real decoded frame hashes and both
audio-track durations with source files, check cross-source seeking, finite
source reads, `co64`/extended `mdat` offsets above 4 GiB, range and `416`
responses, source replacement/account revocation and token/HTTP identities, and
cancel a live real FFmpeg PID at close, clear and account replacement. Telegram
transport and the automated external-player child are controlled fixtures;
successful synthetic journeys are not installed-player or real-Telegram
acceptance.

Split storage and cleanup browser journeys exercise the production Settings
page in English and Chinese, including device-local persistence and account
fencing. Native lifecycle journeys use real FFmpeg, private staging, filesystem
leases and restartable receipts. A controlled remote service retains the actual
uploaded payload, which is decoded separately to compare frame order and both
audio streams with the source. Capacity-loss tests replace only the available
space sensor in a marked native fixture; they do not fill a real C: or D: volume.

Installed Windows/real Telegram acceptance remains separate: play the reporter's
original files and codecs, seek across segment boundaries, pause/resume each
upload stage, browse and transfer during playback, close using both the app and
OS controls, launch an actual VLC/mpv/PotPlayer and switch accounts. Measure
cross-part frame and audio gaps with the original movie under normal and degraded
network conditions; passing short synthetic clips is not seamless-playback
acceptance. Check startup near the reporter's 45:29 position, the full-movie
duration and seek to the last part, cross-boundary audio/video continuation,
automatic advancement after PotPlayer reaches a part end, pause and
resume after ten minutes, scaling at 100/125/150 percent, window reuse, and
fullscreen return with only one set of window controls. Do not report these
checks as passed based on fixture or synthetic results. No Android project
changes or publication are part of this work.
