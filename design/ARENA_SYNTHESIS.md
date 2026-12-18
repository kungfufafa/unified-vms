# Arena Synthesis Record — Unified VMS UI Overhaul

## 1. Cross-Judge Evaluation (`codex/gpt-6.3-astra`)

Evaluated all three candidates against `/Users/apriansyahrs/Documents/Code/unified-vms/design/GROUNDING.md` and the three user pillars (*Mudah digunakan*, *Nyaman 24/7*, *Ga khawatir banyak device*):

| Criterion | Candidate 1 (Control Room + Fleet Hub) | Candidate 2 (Calm Operator Studio) | Candidate 3 (Scale-First Command Deck) |
|---|---:|---:|---:|
| Mudah digunakan | 4 | 4 | 3 |
| Nyaman 24/7 | 4 | 4 | 3 |
| Multi-device scale confidence | 4 | 4 | 4 |
| Domain & feature-flow accuracy | 3 | 2 | 2 |
| GPUI implementability & Figma cleanliness | 4 | 4 | 3 |
| **Total** | **19 / 25** | **18 / 25** | **15 / 25** |

## 2. Winning Base & Core Rationale

**Winning Base:** **Candidate 1 (`Tactical Control Room + Fleet Attention Hub`)**
- Preserves maximum uninterrupted video wall canvas via **1 unified 48px workspace top bar + 52px slim primary icon rail + collapsible 272px drawer** (~112px reclaimed vertically vs legacy).
- Solves tile friction cleanly: **click selects**, **double-click non-destructively maximizes `1×1`** (preserving slots `2..16`), and the **bottom 7-position hover tile strip** dims unsupported tools with explicit tooltips so muscle memory stays consistent across all 7 vendor connection modes.
- Surfaces scale problems without alert fatigue: **Fleet Attention Drawer** isolates only problematic devices with direct inline recovery (`Check`, `Edit`, `Enter Password`) and treats lockout countdowns as a first-class state.
- Unifies `rec.position` across Playback, `"Play this time on all cameras"` Sync mode, and MP4 Export.

## 3. Grafts Folded Into the Synthesized Design

1. **From Candidate 2 — Collapsible Selected-Camera Inspector (`Right Inspector`)**:
   - Collapsed by default on dense `3×3` / `4×4` walls (toggleable from top bar or tile HUD, plus wall-only shortcut `W`).
   - Houses labelled `Playback`, `Details`, `PTZ` wheel/pad, `Digital Zoom 1×/2×/4×`, `Audio`/`Talk`/`Snapshot`, `Edit Camera / RTSP overrides`, and `Stream Health` telemetry (Transport, Latency, Bitrate, Clock Offset, Diagnostics) without cramping tiles or forcing modal jumps.
2. **From Candidate 2 — Visual Refinement, Selection Correspondence & Illustrated Camera Feeds**:
   - High-legibility neutral dark/warm-light palette with WCAG >= 4.5:1 contrast across every badge in both Dark and Light modes (keeping the video canvas dark `#090B0E` in both themes).
   - Clear visual link between selected wall tile and highlighted sidebar row, plus clean architectural SVG camera scene illustrations for crisp Figma `html_to_figma` rendering and zero external image dependencies.
3. **From Candidate 3 — Smart Sidebar `Issues` / `Healthy` Filters & Expandable Device-to-Camera Rows**:
   - Optional `Sites | Issues (N) | Healthy | Views` pills at the top of the camera drawer let operators isolate unhealthy devices or browse camera slots (`S1`, `S7`) immediately at 60–100+ devices.
4. **From Candidate 3 — Bounded Numeric Fleet Pulse & Visible Alarm Watch Pill**:
   - Replaces Candidate 1's per-device micro-ticks (which overflow at 100 devices) with a bounded numeric pulse (`62 cams · 5/10 OK · 5 attention`, matching true channel/device state) and a clear `Alarms · 2 NVR` pill with unread count badge.

## 4. Mandatory P0 & P1 Fixes Applied During Synthesis

### P0 — Operator Trust & Domain Correctness
1. **Centralized Live-Tool Cleanup**: Navigating tabs/pages, changing views/locations/pages, closing/replacing tiles, or removing a device ALWAYS cleanly terminates active `PTZ`, single-tile `Audio`, and `2-Way Talk` (2m timer) so a microphone never stays open invisibly.
2. **Truthful Playback State Machine (`live` | `single` | `sync`)**: `"Back to live"` and alarm `"View live"` strictly restore live feeds and close playback; empty recording ranges disable MP4 export (`Export` cannot run on 0 spans).
3. **Unified Lockout & Capability Guard**: Wizard, Edit Connection, Fleet Attention Drawer, Batch Checks, and Playback share one credential refusal tracker (`held` state, Edit rejection holds, working `Use HTTPS` toggle disabling HTTP Talk, and automatic lockout countdown expiry transition).
4. **Complete RBAC Enforcement**: Editable per-site matrix including `Snapshot`, role ceiling visual caps (`Operator` capped at `Live`, `Recordings`, `Snapshot`), `Administrator` blocked from creating/modifying `SystemOwner`, site-scoped actions, `Recordings-only` tile variant, and role-appropriate recovery copy (`"Ask an administrator..."` for Operators/Supervisors).

### P1 — Full 8-Flow Overhaul Completeness
5. **Bounded Fleet Pulse Accuracy**: Exact separation of healthy vs degraded (`P2P Relay`) vs unavailable (`Offline`, `Locked`, `Wrong Code`, `No Password`), plus exact live camera counts.
6. **Complete F1 & F8 Flows**: First-run `SystemOwner` bootstrap, First-run `.uvms` import + Admin Proof, Standard Sign-in, Session Expired, Keyring Unavailable, `.uvms` Export/Import collision preview + post-import batch checks (up to 64 devices), and Software Update with Export-in-Progress guard + `"SHA-256 verified"` fix (resolving legacy `colors().ok` literal bug).
7. **Complete Management & 12 Tile Variants**: Location & Saved Layout CRUD with destructive confirmations (plus Save/Discard when editing layouts), Camera Edit modal/drawer from both Devices & Locations with RTSP override validation, Site CRUD, and all 12 tile states (including `Stalled`, `Basic Auth Unsupported`, and `Recordings-only`).
8. **WCAG Contrast, Export Custom Range & Event Filtering**: >= 4.5:1 badge contrast in Dark & Light themes, custom clip duration + presets, camera-specific event filtering, and visible alarm-watch recorder count.

## 5. Target Figma File Status

- File `https://www.figma.com/design/eMewXbO5BL0gG3wM4C3szJ/unified-vms` is empty (`0:1 Page 1` has no frames or custom notes).
- Available `claudeAgent` Figma MCP tools: `html_to_figma` (max 20 `.f` elements per call, max 50 MB, self-contained HTML without external links), `use_figma` (Plugin API JS for naming frames/pages and cleanup), `get_screenshot`, and `save_file_version`.
