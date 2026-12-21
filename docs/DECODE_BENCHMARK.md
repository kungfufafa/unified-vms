# 16-tile decode benchmark

`vms-bench` measures the cost and frame cadence of decoding a live-wall-sized workload without
cameras, network access, or a display. By default it runs 16 concurrent 640×360 H.264 tiles at
15 fps. It generates one two-second test-pattern clip before sampling, then replays its compressed
frames at the target rate in independent GStreamer pipelines. Like the desktop's RTSP path, the
decoded output passes through `videoconvert` and `videoscale` to system-memory BGRA. This is a decode
benchmark, not an RTSP, GPUI rendering, or camera compatibility test.

## Install and run

Use the repository's Rust toolchain and install the GStreamer runtime and development libraries
including Base, Good, Bad, Ugly and libav plugins. The fixture uses `x264enc` and `h264parse`
(`x265enc` and `h265parse` for `--codec h265`). Software decode and fallback use
`avdec_h264` or `avdec_h265`.

* **Linux / VA-API:** On Debian/Ubuntu, install `pkg-config`, `libgstreamer1.0-dev`,
  `libgstreamer-plugins-base1.0-dev`, and `gstreamer1.0-{tools,plugins-base,plugins-good,plugins-bad,plugins-ugly,libav}`.
  For GPU decode, install the VA driver for your GPU, ensure your user can access the DRM render
  node, and run `gst-inspect-1.0 vah264dec` (older releases: `vaapih264dec` via the optional
  `gstreamer1.0-vaapi` package). Use `--decoder vaapi`.
* **Windows / D3D11:** Install the official MSVC GStreamer development and runtime packages with
  the relevant plugin sets, and load `scripts/env.ps1` in PowerShell (`. .\scripts\env.ps1`) or
  source `scripts/env.sh` in Git Bash. Check `gst-inspect-1.0 d3d11h264dec` on a machine with a
  D3D11-capable driver. Use `--decoder d3d11`.
* **macOS / VideoToolbox:** Install GStreamer with the encoder, libav and AppleMedia plugins, and
  make sure its pkg-config files and tools are on the build environment's search paths.
  Check `gst-inspect-1.0 vtdec_hw`. Use `--decoder vt`.
* **Software:** Use `--decoder software` (no GPU or GPU driver needed). Use `--decoder auto`
  to try the platform's GPU decoder before software. Explicit GPU modes also fall back to software
  if the factory is missing or the tile cannot produce its first frame with that decoder. Reports
  identify the decoder that actually ran and why earlier candidates failed. A stream or device
  failure after startup aborts the run rather than mixing decoder modes within a measurement.

From the repo root, use a release build for comparisons:

```sh
cargo run --release -p vms-bench -- --decoder auto --tiles 16 --resolution 640x360 --codec h264 --fps 15 --warmup 3 --duration 10 --json decode-auto.json
cargo run --release -p vms-bench -- --decoder software --tiles 16 --resolution 640x360 --codec h264 --fps 15 --warmup 3 --duration 10 --json decode-software.json
```

Swap `auto` for `vaapi`, `d3d11`, or `vt` for a GPU-specific comparison. For a CI GPU gate,
add `--no-fallback` to require hardware decoding on every tile. Alternate hardware factories
can still be tried, but if any tile cannot start hardware decoding the run exits with status 1
without writing a report. This flag cannot be combined with `--decoder software`.

`--resolution` accepts even dimensions from `16x16` to `3840x2160`. The default
`--sink fakesink` discards decoded frames; `--sink appsink` pulls/discards them through an
application callback. Other compatible video sink factories with a static `sink` pad can be
selected, but their work counts against the overhead estimate. The sink factory and JSON
destination are checked before the benchmark starts. To write to a filename beginning with a
dash, use a path like `./-report.json`. Run
`cargo run -p vms-bench -- --help` for the complete options.

## Read the report

The JSON file uses `schema_version: 1` with `config`, `host`, `baseline`, `decode`,
`overhead`, `tiles`, and `threshold_failures`. A readable summary is printed to stdout.

* **CPU and RAM:** Process CPU average and p95, and sampled RSS average and peak, over each
  measurement window (~250 ms samples). CPU is in percent of one logical core (200% = two
  cores); JSON RSS is in bytes and the stdout table uses MiB. Host metadata includes OS,
  architecture, CPU model, core counts, total RAM and the GStreamer version.
* **Overhead:** The baseline paces the same compressed input directly into `fakesink`, without
  parsing, decoding, converting, scaling, or rendering. The difference in process CPU averages,
  divided by tile count, is the estimated CPU overhead per stream, in percentage points of one
  core. It includes all work after the baseline split (including any GPU-to-CPU copy and chosen
  sink), not decoder latency or GPU utilization. A small negative difference can occur due to
  noise. Fixture encoding, startup and per-phase warmup are excluded.
* **Cadence:** Measured at the sink pad before rendering: frames delivered, fps, mean/p95/p99/max
  arrival interval and absolute jitter (absolute deviation from the target frame period).
  A frame is late if it arrives more than one target period past its PTS on the pipeline clock;
  this includes decoder buffering. Estimated drops are the deficit between target and delivered
  frames in the time window, not a decoder or transport loss counter. Window boundaries and
  buffered frames can affect the deficit. Distributions are null when fewer than two frames
  arrive. Averages and percentiles are based on recorded samples, not extrapolated.

Optionally add `--max-cpu-p95`, `--max-rss-mib`, `--min-tile-fps`, and/or
`--max-jitter-ms` to enforce budgets. The per-tile limits apply to every tile.
Exceeded limits are listed in the report and on stderr, and cause exit status 2 after writing
the JSON. Startup, pipeline and output errors return status 1. Compare repeated runs with the
same build, inputs, and sink before setting budgets.

## Verified sample: Linux VM without a GPU

Release build, Ubuntu 22.04 x86-64, 4 logical cores, 15.6 GiB RAM, GStreamer 1.20.3:

```sh
cargo run --release -p vms-bench -- --decoder auto --warmup 2 --duration 5 --json auto.json
cargo run --release -p vms-bench -- --decoder vaapi --warmup 2 --duration 5 --json vaapi.json
```

Both runs used the default 16 × 640×360 H.264 streams at 15 fps and `fakesink`. All 16 tiles
in each run reported `avdec_h264` and `software_fallback: true` (no VA-API decoder factory).

| Requested decoder | Tile FPS range | Decode CPU avg / p95 | Decode RSS avg / peak | Overhead (CPU points/tile) |
| --- | ---: | ---: | ---: | ---: |
| `auto` | 14.8–15.0 | 17.86% / 27.72% | 118.20 / 119.40 MiB | +1.07 |
| `vaapi` | 15.0–15.0 | 21.10% / 31.68% | 117.66 / 118.32 MiB | +1.24 |

These are software-fallback measurements, not GPU performance results or recommended budgets.
