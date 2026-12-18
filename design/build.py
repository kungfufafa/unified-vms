#!/usr/bin/env python3
"""Unified VMS UI overhaul: studio design system & 41 single-state screens across 8 chapters on 1 unified Figma page.

    python3 design/build.py           -> design/mockups.html (captioned guide) and
                                         design/frames/01.html .. 41.html (one frame each)
    python3 design/build.py --import  -> design/import/B1.html .. B3.html (<=14 frames per batch
                                         for html_to_figma), chapter files P00..P07, and
                                         design/import/manifest.json (singlePage metadata + placards)
    python3 design/build.py --contrast -> prints the WCAG table of DESIGN_SPEC.md §3 (every build
                                         also fails if any pair drops below 4.5:1)

Grounded in design/GROUNDING.md and design/ARENA_SYNTHESIS.md. Colors are the overhaul
Palette of design/DESIGN_SPEC.md (dark first, light parity, video surface dark in both).
Icons are the app's own Lucide set (apps/desktop/assets/icons, 48 files) plus the new
Lucide icons inlined below. Camera feeds are flat SVG scenes, so every frame is vector
and self-contained: no fonts, images or scripts are fetched.
"""
import base64
import colorsys
import json
import pathlib
import re
import sys

LITE = "--import" in sys.argv
ROOT = pathlib.Path(__file__).resolve().parent
ICON_DIR = ROOT.parent / "apps/desktop/assets/icons"

# The 48 icons on disk (GROUNDING §5). map-pin.svg was deleted and is never read.
DISK_ICONS = set(
    "arrow-down arrow-left-right arrow-left arrow-right arrow-up bell camera check chevron-down "
    "chevron-left chevron-right circle-alert copy download eye-off eye folder-open grid-2x2 grid-3x3 "
    "grid-4x4 info key-round loader-circle lock-open lock log-out mic minus moon move pause pencil play "
    "plus refresh-cw scroll-text server settings-2 square sun trash-2 triangle-alert users video "
    "volume-2 volume-x x zoom-in".split()
)
_SHIELD = ('<path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 '
           '4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/>')
# New Lucide icons for the overhaul (DESIGN_SPEC §8). Inline so nothing new is read from disk.
NEW_ICONS = {
    "activity": '<path d="M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2"/>',
    "shield-alert": _SHIELD + '<path d="M12 8v4"/><path d="M12 16h.01"/>',
    "shield-check": _SHIELD + '<path d="m9 12 2 2 4-4"/>',
    "command": '<path d="M15 6v12a3 3 0 1 0 3-3H6a3 3 0 1 0 3 3V6a3 3 0 1 0-3 3h12a3 3 0 1 0-3-3"/>',
    "maximize-2": '<path d="M15 3h6v6"/><path d="m21 3-7 7"/><path d="m3 21 7-7"/><path d="M9 21H3v-6"/>',
    "minimize-2": '<path d="m14 10 7-7"/><path d="M20 10h-6V4"/><path d="m3 21 7-7"/><path d="M4 14h6v6"/>',
    "panel-left-close": '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18"/><path d="m16 15-3-3 3-3"/>',
    "panel-left-open": '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M9 3v18"/><path d="m14 9 3 3-3 3"/>',
    "panel-right": '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M15 3v18"/>',
    "film": '<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M7 3v18"/><path d="M3 7.5h4"/><path d="M3 12h18"/><path d="M3 16.5h4"/><path d="M17 3v18"/><path d="M17 7.5h4"/><path d="M17 16.5h4"/>',
    "history": '<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/><path d="M12 7v5l4 2"/>',
    "sliders-horizontal": '<path d="M21 4h-7"/><path d="M10 4H3"/><path d="M21 12h-9"/><path d="M8 12H3"/><path d="M21 20h-5"/><path d="M12 20H3"/><path d="M14 2v4"/><path d="M8 10v4"/><path d="M16 18v4"/>',
    "file-spreadsheet": '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M8 13h2"/><path d="M14 13h2"/><path d="M8 17h2"/><path d="M14 17h2"/>',
    "search": '<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>',
    "calendar": '<path d="M8 2v4"/><path d="M16 2v4"/><rect width="18" height="18" x="3" y="4" rx="2"/><path d="M3 10h18"/>',
    "clock": '<circle cx="12" cy="12" r="10"/><path d="M12 6v6l4 2"/>',
    "qr-code": '<rect width="5" height="5" x="3" y="3" rx="1"/><rect width="5" height="5" x="16" y="3" rx="1"/><rect width="5" height="5" x="3" y="16" rx="1"/><path d="M21 16h-3a2 2 0 0 0-2 2v3"/><path d="M21 21v.01"/><path d="M12 7v3a2 2 0 0 1-2 2H7"/><path d="M3 12h.01"/><path d="M12 3h.01"/><path d="M12 16v.01"/><path d="M16 12h1"/><path d="M21 12v.01"/><path d="M12 21v-1"/>',
    "cloud": '<path d="M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z"/>',
    "network": '<rect x="16" y="16" width="6" height="6" rx="1"/><rect x="2" y="16" width="6" height="6" rx="1"/><rect x="9" y="2" width="6" height="6" rx="1"/><path d="M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3"/><path d="M12 12V8"/>',
    "radio": '<path d="M4.9 19.1C1 15.2 1 8.8 4.9 4.9"/><path d="M7.8 16.2c-2.3-2.3-2.3-6.1 0-8.5"/><circle cx="12" cy="12" r="2"/><path d="M16.2 7.8c2.3 2.3 2.3 6.1 0 8.5"/><path d="M19.1 4.9C23 8.8 23 15.1 19.1 19"/>',
    "building-2": '<path d="M6 22V4a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v18Z"/><path d="M6 12H4a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2h2"/><path d="M18 9h2a2 2 0 0 1 2 2v9a2 2 0 0 1-2 2h-2"/><path d="M10 6h4"/><path d="M10 10h4"/><path d="M10 14h4"/><path d="M10 18h4"/>',
    "power": '<path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/>',
    "bookmark": '<path d="m19 21-7-4-7 4V5a2 2 0 0 1 2-2h10a2 2 0 0 1 2 2v16z"/>',
    "timer": '<path d="M10 2h4"/><path d="M12 14l3-3"/><circle cx="12" cy="14" r="8"/>',
    "keyboard": '<path d="M10 8h.01"/><path d="M12 12h.01"/><path d="M14 8h.01"/><path d="M16 12h.01"/><path d="M18 8h.01"/><path d="M6 8h.01"/><path d="M7 16h10"/><path d="M8 12h.01"/><rect width="20" height="16" x="2" y="4" rx="2"/>',
    "user": '<path d="M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2"/><circle cx="12" cy="7" r="4"/>',
    "wrench": '<path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/>',
    "list-filter": '<path d="M3 6h18"/><path d="M7 12h10"/><path d="M10 18h4"/>',
    "hard-drive": '<path d="M22 12H2"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/><path d="M6 16h.01"/><path d="M10 16h.01"/>',
    "upload": '<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><path d="m17 8-5-5-5 5"/><path d="M12 3v12"/>',
    "bell-off": '<path d="M10.27 21a2 2 0 0 0 3.46 0"/><path d="M17 17H4a1 1 0 0 1-.74-1.67C4.59 13.96 6 12.5 6 8a6 6 0 0 1 .26-1.74"/><path d="m2 2 20 20"/><path d="M8.67 3A6 6 0 0 1 18 8c0 2.69.79 4.66 1.68 6"/>',
}
_icons = {}


def ic(name, size=16, cls="", sw=1.75):
    if name not in _icons:
        if name in NEW_ICONS:
            _icons[name] = NEW_ICONS[name]
        else:
            assert name in DISK_ICONS, f"icon {name} is neither on disk nor inlined"
            svg = (ICON_DIR / f"{name}.svg").read_text()
            inner = re.search(r"<svg[^>]*>(.*)</svg>", svg, re.S).group(1)
            _icons[name] = re.sub(r"\s+", " ", inner).replace(" />", "/>").strip()
    c = f' class="ic {cls}"' if cls else ' class="ic"'
    return (f'<svg{c} width="{size}" height="{size}" viewBox="0 0 24 24" fill="none" stroke="currentColor" '
            f'stroke-width="{sw}" stroke-linecap="round" stroke-linejoin="round">{_icons[name]}</svg>')


def grid_ic(n, size=16):
    g, r = 16 / n, []
    for y in range(n):
        for x in range(n):
            r.append(f'<rect x="{4 + x * g + .6:.2f}" y="{4 + y * g + .6:.2f}" width="{g - 1.2:.2f}" height="{g - 1.2:.2f}" rx="0"/>')
    return f'<svg class="ic" width="{size}" height="{size}" viewBox="0 0 24 24" fill="currentColor">{"".join(r)}</svg>'


LOGO = ('<svg width="26" height="26" viewBox="0 0 26 26" fill="none"><rect x="1" y="1" width="24" height="24" rx="0" '
        'stroke="currentColor" stroke-width="1.6"/><rect x="7.5" y="7.5" width="11" height="11" rx="0" stroke="currentColor" stroke-width="1.6"/>'
        '<rect x="11" y="11" width="4" height="4" rx="0" fill="#FF5A00"/></svg>')

# ── CSS: one stylesheet, Factory core-v2 sharp non-rounded dark by default, `.f.lt` is light ─
SANS = "'Geist',Inter,-apple-system,BlinkMacSystemFont,'Segoe UI',system-ui,sans-serif"
MONO = "'Geist Mono','JetBrains Mono',Menlo,ui-monospace,monospace"
CSS = """
*{box-sizing:border-box;margin:0;padding:0}
body{background:#070606;padding:48px;display:flex;flex-direction:column;gap:56px;align-items:flex-start;font-family:SANS}
.pgh{font:500 30px/38px SANS;letter-spacing:-0.02em;color:#FDFCFB;margin-top:24px}
.pgh small{display:block;font:400 15px/22px SANS;letter-spacing:0;color:#9C938D;margin-top:4px}
.cap{font:500 17px/24px SANS;letter-spacing:-0.015em;color:#FDFCFB;margin-bottom:12px;max-width:1440px}
.cap small{display:block;font:400 13px/19px SANS;letter-spacing:0;color:#9C938D;margin-top:2px}
.f{--bgd:#0C0B0A;--bg:#121110;--card:#171514;--rs:#1E1B19;--hv:#262220;--bd:#3D3734;--bd2:#262220;--sel:#2A1C14;--tx:#FDFCFB;--tx2:#C4BCB6;--mu:#9C938D;--ac:#FF5A00;--ach:#E04F00;--onac:#0A0500;--ink:#FF945C;--ok:#5EC96F;--wa:#EDAA3B;--da:#FF7A70;--dfill:#C92A1D;--okb:rgba(94,201,111,.12);--wab:rgba(237,170,59,.13);--dab:rgba(255,122,112,.12);--acb:rgba(255,90,0,.16);--scrim:rgba(6,5,5,.68);--sh:0 8px 16px rgba(0,0,0,.62);--onda:#1A0605;
width:1440px;height:900px;position:relative;overflow:hidden;background:var(--bg);color:var(--tx);font:13px/18px SANS;letter-spacing:-0.01em;-webkit-font-smoothing:antialiased;flex:none}
.f.lt{--bgd:#FFFFFF;--bg:#F6F4F2;--card:#FFFFFF;--rs:#F1EEEB;--hv:#E8E3DF;--bd:#C9C1BA;--bd2:#E2DCD7;--sel:#F7EAE2;--tx:#1D1A18;--tx2:#524A45;--mu:#695F5A;--ac:#FF5A00;--ach:#E04F00;--onac:#0A0500;--ink:#A63A00;--ok:#266E2C;--wa:#824F05;--da:#AD2215;--dfill:#C92A1D;--okb:rgba(38,110,44,.10);--wab:rgba(130,79,5,.11);--dab:rgba(173,34,21,.08);--acb:rgba(255,90,0,.09);--scrim:rgba(24,20,18,.42);--sh:0 8px 16px rgba(24,20,18,.16);--onda:#FFFFFF}
.ic{flex:none;display:block}
.row{display:flex;align-items:center}.col{display:flex;flex-direction:column}.wrap{flex-wrap:wrap}
.g2{gap:2px}.g4{gap:4px}.g6{gap:6px}.g8{gap:8px}.g10{gap:10px}.g12{gap:12px}.g16{gap:16px}.g20{gap:20px}.g24{gap:24px}.sp{flex:1}.fx{flex:1;min-width:0}
.t2{color:var(--tx2)}.mu{color:var(--mu)}.ok{color:var(--ok)}.wa{color:var(--wa)}.da{color:var(--da)}.ink{color:var(--ink)}
.b{font-weight:600}.m{font-weight:500}.sm{font-size:12px;line-height:16px}.xs{font-size:11px;line-height:14px}.lg{font-size:15px;line-height:20px}
.mono{font-family:MONO;font-variant-numeric:tabular-nums}
.el{white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.nw{white-space:nowrap}
.hr{height:1px;background:var(--bd2);flex:none}
.vs{width:1px;height:20px;background:var(--bd);flex:none}
.rail{position:absolute;left:0;top:0;width:52px;height:900px;background:var(--bgd);border-right:1px solid var(--bd2);display:flex;flex-direction:column;align-items:center;padding:9px 0 10px;gap:4px}
.logo{width:32px;height:32px;display:flex;align-items:center;justify-content:center;color:var(--tx);margin-bottom:8px}
.rb{width:38px;height:38px;border-radius:0;display:flex;align-items:center;justify-content:center;color:var(--mu);position:relative;flex:none}
.rb.on{background:var(--rs);color:var(--tx);border:1px solid var(--bd2)}
.rbi{position:absolute;left:-7px;top:7px;width:2px;height:22px;border-radius:0;background:var(--ac)}
.rbn{position:absolute;right:2px;top:3px;min-width:15px;height:15px;padding:0 4px;border-radius:0;background:var(--wa);color:#161108;font:700 9.5px/15px MONO;text-align:center}
.rb.off{opacity:.35}
.ver{font:10px/12px MONO;color:var(--mu);margin-top:4px}
.bar{position:absolute;left:52px;top:0;right:0;height:48px;background:var(--bgd);border-bottom:1px solid var(--bd2);display:flex;align-items:center;gap:8px;padding:0 10px 0 8px}
.ib{width:30px;height:30px;border-radius:0;display:flex;align-items:center;justify-content:center;color:var(--tx2);flex:none}
.ib.on{background:var(--rs);color:var(--tx);border:1px solid var(--bd2)}
.ib.bd{border:1px solid var(--bd)}
.tabs{display:flex;align-self:stretch;min-width:0}
.vt{display:flex;align-items:center;gap:6px;padding:0 10px;font-size:12.5px;color:var(--tx2);border-bottom:2px solid transparent;border-top:2px solid transparent;white-space:nowrap}
.vt.on{color:var(--tx);border-bottom-color:var(--ac);font-weight:600}
.vt .ic{color:var(--mu)}
.chipc{display:flex;align-items:center;gap:6px;height:28px;padding:0 9px;border-radius:0;border:1px solid var(--bd);font-size:12px;color:var(--tx2);white-space:nowrap;flex:none}
.chipc.ed{border-color:var(--ac);background:var(--acb);color:var(--ink);font-weight:600}
.chipc.on{color:var(--ink);border-color:var(--ink)}
.chipc.dis{opacity:.45}
.pttl{font-size:14px;font-weight:500;letter-spacing:-0.015em;padding-left:6px;white-space:nowrap}
.pulse{display:flex;align-items:center;gap:7px;height:30px;padding:0 9px 0 10px;border-radius:0;border:1px solid var(--bd);font-size:12px;color:var(--tx2);white-space:nowrap;flex:none;background:var(--bgd)}
.pulse.att{border-color:rgba(237,170,59,.55);background:var(--wab)}
.f.lt .pulse.att{border-color:rgba(130,79,5,.45)}
.pulse.calm{border-color:rgba(94,201,111,.45);background:var(--okb)}
.pulse b{color:var(--tx);font-weight:600}
.pulse .ic{color:var(--wa)}
.pulse.calm .ic{color:var(--ok)}
.gsw{display:flex;gap:1px;padding:2px;border-radius:0;border:1px solid var(--bd2);background:var(--rs);flex:none}
.gsw div{width:28px;height:26px;border-radius:0;display:flex;align-items:center;justify-content:center;color:var(--mu)}
.gsw div.on{background:var(--bgd);color:var(--tx);border:1px solid var(--bd)}
.apill{display:flex;align-items:center;gap:6px;height:30px;padding:0 6px 0 9px;border-radius:0;border:1px solid var(--bd);font-size:12px;color:var(--tx2);white-space:nowrap;flex:none;position:relative}
.apill.unseen{border-color:rgba(255,122,112,.5);background:var(--dab);color:var(--tx)}
.f.lt .apill.unseen{border-color:rgba(173,34,21,.4)}
.apill .wd{width:7px;height:7px;border-radius:0;background:#5EC96F;flex:none}
.cnt{min-width:18px;height:18px;padding:0 5px;border-radius:0;background:var(--da);color:var(--onda);font:700 11px/18px MONO;text-align:center;flex:none}
.f.lt .cnt{background:var(--dfill);color:#fff}
.jump{display:flex;align-items:center;gap:6px;height:30px;padding:0 7px;border-radius:0;border:1px solid var(--bd);color:var(--mu);font-size:12px;flex:none}
.kbd{font:10.5px/14px MONO;padding:1px 5px;border-radius:0;border:1px solid var(--bd);color:var(--tx2);background:var(--rs);white-space:nowrap}
.av{width:28px;height:28px;border-radius:0;background:var(--rs);border:1px solid var(--bd);font:600 11px MONO;display:flex;align-items:center;justify-content:center;flex:none;color:var(--tx)}
.xpill{display:flex;align-items:center;gap:7px;height:30px;padding:0 10px;border-radius:0;border:1px solid var(--ac);background:var(--acb);color:var(--ink);font-size:12px;font-weight:600;white-space:nowrap;flex:none}
.mbar{width:46px;height:4px;border-radius:0;background:var(--bd);overflow:hidden;flex:none}.mbar i{display:block;height:4px;background:var(--ac)}
.kpill{display:flex;align-items:center;gap:6px;height:30px;padding:0 10px;border-radius:0;background:var(--wab);color:var(--wa);border:1px solid rgba(237,170,59,.5);font-size:12px;font-weight:600;white-space:nowrap;flex:none}
.drw{position:absolute;left:52px;top:48px;width:272px;bottom:0;background:var(--bg);border-right:1px solid var(--bd2);display:flex;flex-direction:column;overflow:hidden}
.dh{padding:10px 10px 6px;display:flex;flex-direction:column;gap:8px}
.srch{display:flex;align-items:center;gap:7px;height:30px;padding:0 9px;border-radius:0;border:1px solid var(--bd);background:var(--bgd);color:var(--mu);font-size:12.5px}
.srch .v{color:var(--tx)}
.spills{display:flex;gap:2px;padding:2px;border-radius:0;border:1px solid var(--bd2);background:var(--rs)}
.spills div{flex:1;height:26px;border-radius:0;display:flex;align-items:center;justify-content:center;gap:4px;font-size:12px;color:var(--tx2);white-space:nowrap}
.spills div.on{background:var(--bgd);color:var(--tx);font-weight:600;border:1px solid var(--bd)}
.spills .n{font:600 10.5px/15px MONO;min-width:16px;height:15px;padding:0 4px;border-radius:0;background:var(--wab);color:var(--wa);text-align:center}
.db{flex:1;padding:0 6px 10px;display:flex;flex-direction:column;overflow:hidden}
.gh{display:flex;align-items:center;gap:6px;padding:10px 6px 4px;font:600 10.5px/14px MONO;letter-spacing:0.06em;text-transform:uppercase;color:var(--mu);white-space:nowrap}
.gh .r{margin-left:auto;font:400 10.5px MONO;letter-spacing:0}
.pin{margin:6px 0 2px;border-radius:0;background:var(--wab);border:1px solid rgba(237,170,59,.35);padding:2px 0 4px}
.f.lt .pin{border-color:rgba(130,79,5,.3)}
.pin .gh{color:var(--wa);padding-top:6px}
.dvr{display:flex;align-items:center;gap:7px;height:28px;padding:0 6px;border-radius:0;font-size:12.5px;color:var(--tx);white-space:nowrap}
.dvr .ic{color:var(--mu)}
.dvr .nm{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis}
.dvr .c{font:11px MONO;color:var(--mu)}
.dvr .c.da,.dvr .c.wa{font:600 11px SANS}.dvr .c.da{color:var(--da)}.dvr .c.wa{color:var(--wa)}
.dvr .fix{font-size:11.5px;color:var(--ink);font-weight:600}
.cr{display:flex;align-items:center;gap:8px;height:26px;padding:0 6px 0 28px;border-radius:0;font-size:12.5px;color:var(--tx2);white-space:nowrap}
.cr.on{color:var(--tx)}
.cr.hl{background:var(--sel);color:var(--tx);border-left:2px solid var(--ac);padding-left:26px}
.cr .nm{flex:1;min-width:0;overflow:hidden;text-overflow:ellipsis}
.dot{width:8px;height:8px;border-radius:0;flex:none;background:var(--mu)}
.dot.s{width:6px;height:6px;border-radius:0}
.dok{background:#5EC96F}.dwa{background:#EDAA3B}.dda{background:#FF7A70}.dmu{background:#948C86}
.f.lt .db .dok,.f.lt .tbl .dok{background:#266E2C}.f.lt .db .dwa,.f.lt .tbl .dwa{background:#824F05}.f.lt .db .dda,.f.lt .tbl .dda{background:#AD2215}
.mini{font:10px/13px MONO;color:var(--mu);border:1px solid var(--bd);border-radius:0;padding:0 4px}
.slot{font:600 10.5px/17px MONO;min-width:22px;height:17px;padding:0 4px;border-radius:0;background:var(--acb);color:var(--ink);text-align:center}
.loc{display:flex;align-items:center;gap:9px;padding:8px;border-radius:0}
.loc.on{background:var(--rs);border-left:2px solid var(--ac);padding-left:6px}
.loc .ic{color:var(--mu)}
.dfoot{padding:10px;border-top:1px solid var(--bd2)}
.main{position:absolute;top:48px;bottom:0;display:flex;flex-direction:column;background:#090908;overflow:hidden}
.page{position:absolute;top:48px;bottom:0;right:0;left:52px;background:var(--bg);padding:18px 22px;display:flex;flex-direction:column;gap:12px;overflow:hidden}
.wall{flex:1;min-height:0;display:grid;gap:2px;padding:2px;background:#090908}
.tile{position:relative;overflow:hidden;background:#11100F;color:#F7F5F3;min-width:0;min-height:0;font-size:12px;line-height:16px}
.scn{position:absolute;left:0;top:0;width:100%;height:100%;display:block}
.ring{position:absolute;left:0;top:0;right:0;bottom:0;border:2px solid #FF5A00}
.ring.red{border-color:#FF7A70}.ring.dash{border-style:dashed}
.ttop{position:absolute;left:0;right:0;top:0;display:flex;align-items:center;gap:6px;padding:7px 64px 18px 8px;background:linear-gradient(rgba(0,0,0,.66),rgba(0,0,0,0))}
.tname{font-weight:600;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;min-width:0}
.tg{font:600 10px/14px MONO;padding:0 5px;border-radius:0;background:rgba(255,255,255,.16);color:#F2EFEC;flex:none;white-space:nowrap}
.tg.br{background:rgba(255,90,0,.26);color:#FFE4D4}
.twin{position:absolute;top:4px;right:4px;display:flex;gap:2px}
.twin .hb{background:rgba(9,9,8,.68)}
.hb{width:26px;height:26px;border-radius:0;display:flex;align-items:center;justify-content:center;color:#E5DFDA;font:700 10.5px/26px MONO;flex:none}
.hb.w{width:30px}
.hb.on{background:#FF5A00;color:#0A0500}
.hb.red{background:#FF7A70;color:#1A0605}
.hb.off{opacity:.3}
.tbdg{position:absolute;left:8px;top:30px;display:flex;gap:4px}
.bdg{display:flex;align-items:center;gap:4px;height:19px;padding:0 6px;border-radius:0;background:rgba(9,9,8,.84);font:600 11px/19px MONO;color:#F2EFEC;white-space:nowrap}
.bdg.acc{background:#4A200A;color:#FFE4D4}.bdg.red{background:#FF7A70;color:#1A0605}.bdg.amb{background:rgba(237,170,59,.92);color:#161108}.bdg.gr{background:rgba(148,140,134,.9);color:#0C0B0A}
.osd{position:absolute;right:8px;bottom:6px;font:600 10px/12px MONO;color:rgba(255,255,255,.86);white-space:nowrap}
.hud{position:absolute;left:0;right:0;bottom:0;height:34px;display:flex;align-items:center;gap:8px;padding:0 5px 0 9px;background:rgba(9,9,8,.88);border-top:1px solid rgba(255,255,255,.08)}
.hst{font:11px/14px MONO;color:#BEB7B1;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;flex:1;min-width:0}
.htools{display:flex;gap:1px;flex:none;margin-left:auto}
.prob{position:absolute;left:0;top:0;right:0;bottom:0;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:5px;padding:30px 14px 10px;text-align:center;background:#141210}
.prob .ic{color:#BEB7B1}.prob.da .ic{color:#FF7A70}.prob.wa .ic{color:#EDAA3B}
.prob b{font-size:12.5px;font-weight:600;color:#F7F5F3}
.prob span{font-size:11.5px;line-height:15px;color:#BEB7B1;max-width:290px}
.prob.glass{background:rgba(9,9,8,.68)}
.vbtn{height:24px;padding:0 10px;border-radius:0;background:rgba(255,255,255,.1);border:1px solid rgba(255,255,255,.18);color:#F7F5F3;font-size:11.5px;line-height:22px;margin-top:4px;display:flex;align-items:center;gap:5px;white-space:nowrap}
.temp{position:absolute;left:6px;top:6px;right:6px;bottom:6px;border:1px dashed #38322F;border-radius:0;display:flex;flex-direction:column;align-items:center;justify-content:center;gap:4px;color:#A39B95;text-align:center;padding:8px}
.temp b{font-size:12px;color:#C4BCB6;font-weight:600}.temp span{font-size:11.5px}
.temp.sel{border:2px dashed #FF5A00;color:#FFB68E}.temp.sel b{color:#FFE4D4}
.tpad{background:#0E0C0B}
.pad{position:absolute;bottom:42px;display:flex;gap:4px;padding:4px;border-radius:0;background:rgba(9,9,8,.86);border:1px solid rgba(255,255,255,.14)}
.pad.r{right:8px}
.pad3{display:grid;grid-template-columns:24px 24px 24px;grid-template-rows:24px 24px 24px}
.pad3 div{border-radius:0;display:flex;align-items:center;justify-content:center;color:#E5DFDA;font:700 10.5px MONO}
.pad3 div.k{background:rgba(255,255,255,.08)}
.zc{display:flex;flex-direction:column;justify-content:space-around;width:24px;border-left:1px solid rgba(255,255,255,.12);padding-left:4px;color:#E5DFDA}
.plbl{position:absolute;top:-17px;left:2px;font:600 10px/12px MONO;letter-spacing:0.06em;text-transform:uppercase;color:#C4BCB6;white-space:nowrap}
.syncbar{height:40px;flex:none;display:flex;align-items:center;gap:8px;padding:0 10px 0 12px;background:#241208;color:#FFE4D4;font-size:12.5px;border-bottom:1px solid #4A240E}
.syncbar b{font-family:MONO;color:#fff}
.sbtn{height:26px;padding:0 9px;border-radius:0;background:rgba(255,255,255,.08);color:#fff;font-size:12px;display:flex;align-items:center;gap:5px;white-space:nowrap}
.sbtn.live{background:#FF5A00;color:#0A0500;font-weight:600}
.fbar{height:36px;flex:none;display:flex;align-items:center;gap:8px;padding:0 10px 0 12px;background:#161413;color:#E5DFDA;font-size:12.5px;border-bottom:1px solid #2E2926}
.btn{display:inline-flex;align-items:center;justify-content:center;gap:6px;height:30px;padding:0 11px;border-radius:0;border:1px solid var(--bd);background:var(--rs);font-size:12.5px;white-space:nowrap;color:var(--tx);flex:none}
.btn.s{height:26px;padding:0 9px;font-size:12px}
.btn.p{background:var(--ac);border-color:var(--ac);color:var(--onac);font-weight:600}
.btn.g{background:transparent;border-color:transparent;color:var(--tx2)}
.btn.d{background:var(--dfill);border-color:var(--dfill);color:#fff;font-weight:600}
.btn.dt{background:transparent;border-color:transparent;color:var(--da)}
.btn.off{opacity:.45}
.btn.w{width:100%}
.btn.lk{background:transparent;border-color:transparent;color:var(--ink);padding:0 4px}
.inp{height:32px;padding:0 10px;border-radius:0;border:1px solid var(--bd);background:var(--bgd);display:flex;align-items:center;gap:8px;font-size:12.5px;color:var(--tx);min-width:0}
.inp .ph{color:var(--mu)}
.inp.foc{border-color:var(--ink);box-shadow:0 0 0 2px var(--acb)}
.inp.err{border-color:var(--da)}
.inp.fill{border-color:var(--ok);background:var(--okb)}
.inp.dis{opacity:.5}
.lbl{font-size:12px;line-height:16px;color:var(--tx2);font-weight:500;margin-bottom:5px}
.hint{font-size:11.5px;line-height:15px;color:var(--mu);margin-top:4px;display:flex;gap:5px;align-items:center}
.hint.da{color:var(--da)}.hint.ok{color:var(--ok)}.hint.wa{color:var(--wa)}
.seg{display:inline-flex;padding:2px;border-radius:0;border:1px solid var(--bd2);background:var(--rs);gap:1px;flex:none}
.seg div{height:26px;padding:0 10px;border-radius:0;font-size:12px;line-height:26px;color:var(--tx2);white-space:nowrap;display:flex;align-items:center;gap:5px}
.seg div.on{background:var(--bgd);color:var(--tx);font-weight:600;border:1px solid var(--bd);line-height:24px}
.seg div em{font-style:normal;font:11px MONO;color:var(--mu)}
.pl{display:inline-flex;align-items:center;gap:5px;height:22px;padding:0 8px;border-radius:0;border:1px solid var(--bd2);font-size:11.5px;font-weight:600;white-space:nowrap;background:var(--rs);color:var(--tx2);flex:none}
.pl.ok{background:var(--okb);border-color:transparent;color:var(--ok)}.pl.wa{background:var(--wab);border-color:transparent;color:var(--wa)}.pl.da{background:var(--dab);border-color:transparent;color:var(--da)}.pl.ac{background:var(--acb);border-color:transparent;color:var(--ink)}
.chip{display:inline-flex;align-items:center;padding:1px 6px;border-radius:0;border:1px solid var(--bd);font-size:11px;line-height:15px;color:var(--tx2);white-space:nowrap}
.chip.off{opacity:.4;text-decoration:line-through}
.chip.on{background:var(--acb);border-color:var(--ac);color:var(--ink)}
.note{display:flex;gap:9px;padding:9px 11px;border-radius:0;font-size:12px;line-height:17px;background:var(--rs);color:var(--tx2);border:1px dashed var(--bd)}
.note .ic{margin-top:1px;color:var(--mu)}
.note b{color:var(--tx)}
.note.wa{background:var(--wab);border:1px solid rgba(237,170,59,.35)}.note.wa .ic{color:var(--wa)}
.note.da{background:var(--dab);border:1px solid rgba(255,122,112,.35)}.note.da .ic{color:var(--da)}
.note.ok{background:var(--okb);border:1px solid rgba(94,201,111,.35)}.note.ok .ic{color:var(--ok)}
.note.ac{background:var(--acb);border:1px solid rgba(255,90,0,.35)}.note.ac .ic{color:var(--ink)}
.sw{width:30px;height:18px;border-radius:0;background:var(--bd);position:relative;flex:none}
.sw i{position:absolute;left:2px;top:2px;width:14px;height:14px;border-radius:0;background:#FDFCFB}
.sw.on{background:var(--ac)}.sw.on i{left:14px;background:var(--onac)}
.ck{width:16px;height:16px;border-radius:0;border:1.5px solid var(--bd);flex:none;display:flex;align-items:center;justify-content:center;color:var(--onac);background:var(--bgd)}
.ck.on{background:var(--ac);border-color:var(--ac)}
.ck.dis{opacity:.35}
.card{background:var(--card);border:1px solid var(--bd2);border-radius:0}
.ch{display:flex;align-items:center;gap:8px;padding:11px 12px;border-bottom:1px solid var(--bd2)}
.ch h2,.h2{font-size:13.5px;line-height:18px;font-weight:600}
.h1{font-size:18px;line-height:24px;font-weight:500;letter-spacing:-0.02em}
.sub{font-size:11.5px;line-height:15px;color:var(--mu)}
.tbl{display:flex;flex-direction:column}
.tr{display:flex;align-items:center;gap:12px;min-height:40px;padding:0 12px;border-bottom:1px solid var(--bd2);font-size:12.5px}
.tr.h{min-height:32px;font:600 10.5px/14px MONO;letter-spacing:0.06em;text-transform:uppercase;color:var(--mu)}
.tr.grp{min-height:32px;background:var(--bg);color:var(--tx2);font-weight:600;font-size:12px}
.tr.hl{background:var(--sel)}
.tr:last-child{border-bottom:0}
.scrim{position:absolute;left:0;top:0;right:0;bottom:0;background:var(--scrim)}
.dlg{position:absolute;background:var(--card);border:1px solid var(--bd);border-radius:0;box-shadow:var(--sh);display:flex;flex-direction:column;overflow:hidden}
.mh{display:flex;align-items:center;gap:10px;padding:13px 14px 12px 18px;border-bottom:1px solid var(--bd2)}
.mh h2{font-size:15px;line-height:20px;font-weight:600}
.mb{padding:16px 18px;display:flex;flex-direction:column;gap:12px}
.mf{display:flex;align-items:center;gap:8px;padding:12px 18px;border-top:1px solid var(--bd2);margin-top:auto}
.steps{display:flex;align-items:center;gap:7px;font-size:12px;color:var(--mu);margin-left:auto;white-space:nowrap}
.steps span{display:flex;align-items:center;gap:6px}
.steps i{width:18px;height:18px;border-radius:0;border:1px solid var(--bd);display:flex;align-items:center;justify-content:center;font:600 10.5px MONO;font-style:normal}
.steps .on{color:var(--tx);font-weight:600}.steps .on i{background:var(--ac);border-color:var(--ac);color:var(--onac)}
.steps .dn i{background:var(--okb);border-color:transparent;color:var(--ok)}
.frm{display:grid;grid-template-columns:1fr 1fr;gap:12px}
.full{grid-column:1/3}
.pop{position:absolute;background:var(--card);border:1px solid var(--bd);border-radius:0;box-shadow:var(--sh);overflow:hidden}
.poph{display:flex;align-items:center;gap:8px;padding:10px 12px;border-bottom:1px solid var(--bd2);font-weight:600}
.mi{display:flex;align-items:center;gap:9px;height:32px;padding:0 9px;border-radius:0;font-size:12.5px;white-space:nowrap}
.mi .ic{color:var(--mu)}.mi .r{margin-left:auto;color:var(--mu);font-size:11.5px}
.mi.on{background:var(--hv)}
.toasts{position:absolute;display:flex;flex-direction:column;gap:8px}
.toast{width:300px;padding:9px 10px 9px 12px;border-radius:0;background:var(--card);border:1px solid var(--bd);box-shadow:var(--sh);font-size:12.5px;line-height:17px;color:var(--tx)}
.toast.al{border-left:3px solid var(--da)}
.toast .sm{color:var(--mu)}
.attn{position:absolute;top:48px;right:0;bottom:0;width:412px;background:var(--bg);border-left:1px solid var(--bd);box-shadow:var(--sh);display:flex;flex-direction:column}
.atc{border:1px solid var(--bd2);border-left:3px solid var(--da);border-radius:0;background:var(--card);padding:10px 12px 11px}
.atc.wa{border-left-color:var(--wa)}
.atc p{margin:7px 0 9px;font-size:12px;line-height:17px;color:var(--tx2)}
.insp{position:absolute;top:48px;right:0;bottom:0;width:300px;background:var(--bg);border-left:1px solid var(--bd2);display:flex;flex-direction:column;overflow:hidden}
.blk{padding:13px 14px;border-top:1px solid var(--bd2)}
.blk:first-child{border-top:0}
.ulab{font:600 10.5px/14px MONO;letter-spacing:0.06em;text-transform:uppercase;color:var(--mu);margin-bottom:9px}
.agrid{display:grid;grid-template-columns:1fr 1fr 1fr;gap:6px}
.agrid div{height:52px;border-radius:0;background:var(--rs);border:1px solid var(--bd2);display:flex;flex-direction:column;align-items:center;justify-content:center;gap:5px;font-size:11.5px;color:var(--tx2)}
.agrid div.on{background:var(--dab);color:var(--da);border-color:var(--da)}
.agrid div.ac{background:var(--acb);color:var(--ink);border-color:var(--ac)}
.wheel{width:124px;height:124px;border-radius:0;border:1px solid var(--bd);background:var(--rs);position:relative;flex:none}
.wheel div{position:absolute;width:30px;height:30px;border-radius:0;display:flex;align-items:center;justify-content:center;color:var(--tx2)}
.kv{display:flex;align-items:center;font-size:12px;line-height:22px}
.kv span:first-child{flex:1;color:var(--mu)}
.pb{flex:none;height:320px;background:var(--bg);color:var(--tx);border-top:1px solid var(--bd);display:flex;flex-direction:column}
.pbh{display:flex;align-items:center;gap:8px;height:44px;padding:0 10px 0 12px;border-bottom:1px solid var(--bd2);flex:none}
.camsw{display:flex;align-items:center;border:1px solid var(--bd);border-radius:0;height:30px}
.camsw .nm{padding:0 8px;font-weight:600;display:flex;align-items:center;gap:6px;white-space:nowrap}
.camsw .nm small{font-weight:400;color:var(--mu);font-size:11.5px}
.pbm{flex:1;min-width:0;display:flex;flex-direction:column;padding:10px 12px 8px;gap:8px}
.pbs{width:420px;flex:none;border-left:1px solid var(--bd2);display:flex;flex-direction:column}
.thumbs{display:grid;grid-template-columns:repeat(8,1fr);gap:4px;height:70px;flex:none}
.th{position:relative;border-radius:0;overflow:hidden;background:#11100F;border:1px solid transparent;color:#BEB7B1;font-size:10.5px;display:flex;align-items:center;justify-content:center}
.th.cur{border-color:var(--ac)}
.th.load{background:#1B1816}
.th.gap{background:#100F0E;color:#8E857E;border:1px dashed #38322F}
.th.fail{background:#17130E;color:#EDAA3B;border:1px dashed #4E3E22}
.th time{position:absolute;left:4px;bottom:3px;font:600 10px/12px MONO;color:#fff}
.kp{display:flex;align-items:center;gap:5px;height:22px;padding:0 8px;border-radius:0;border:1px solid var(--bd);font-size:11.5px;color:var(--mu);white-space:nowrap}
.kp i{width:8px;height:8px;border-radius:0;background:var(--bd)}
.kp.on{color:var(--tx);background:var(--rs)}
.tl{position:relative;height:70px;flex:none;border-radius:0;background:var(--bgd);border:1px solid var(--bd2);overflow:hidden}
.tls{position:absolute;border-radius:0}
.tlk{position:absolute;top:0;bottom:0;width:1px;background:var(--bd2)}
.tlk span{position:absolute;bottom:2px;left:4px;font:10px/12px MONO;color:var(--mu);white-space:nowrap}
.tlhead{position:absolute;top:0;bottom:0;width:2px;background:var(--ac)}
.tlhv{position:absolute;top:0;bottom:0;width:1px;background:var(--mu)}
.tlhv span{position:absolute;top:3px;left:5px;font:600 10.5px/14px MONO;background:var(--rs);border:1px solid var(--bd);border-radius:0;padding:0 4px;white-space:nowrap;color:var(--tx)}
.pbsec{padding:10px 12px;border-bottom:1px solid var(--bd2)}
.rec{display:flex;align-items:center;gap:8px;height:29px;padding:0 6px 0 12px;font-size:12px;border-bottom:1px solid var(--bd2);white-space:nowrap}
.rec i{width:8px;height:8px;border-radius:0;flex:none}
.prog{padding:8px 10px;border-radius:0;background:var(--acb);border:1px solid rgba(255,90,0,.35);font-size:12px}
.prog.dn{background:var(--okb);border-color:rgba(94,201,111,.35)}
.pbar{height:4px;border-radius:0;background:var(--bd);overflow:hidden;margin-top:6px}.pbar i{display:block;height:4px;background:var(--ac)}
.cal{display:grid;grid-template-columns:repeat(7,1fr);gap:2px}
.cal span{font-size:10.5px;color:var(--mu);text-align:center;line-height:20px}
.cal div{height:30px;border-radius:0;font:12px/30px MONO;text-align:center;position:relative;color:var(--tx)}
.cal div.dis{color:var(--mu);opacity:.45}
.cal div.td{border:1px solid var(--bd);line-height:28px}
.cal div.on{background:var(--ac);color:var(--onac);font-weight:600}
.cal div i{position:absolute;left:50%;bottom:3px;width:4px;height:4px;margin-left:-2px;border-radius:0;background:#5C7085}
.brand{border:1px solid var(--bd2);border-radius:0;padding:12px;background:var(--bg)}
.modeb{display:flex;align-items:center;gap:8px;height:34px;padding:0 10px;border-radius:0;border:1px solid var(--bd);background:var(--card);font-size:12.5px;white-space:nowrap}
.modeb .ic{color:var(--mu)}.modeb small{margin-left:auto;color:var(--mu);font-size:11px}
.modeb.on{border-color:var(--ac);background:var(--acb)}
.scan{display:flex;align-items:center;gap:10px;padding:7px 10px;border-radius:0;border:1px solid var(--bd2);font-size:12.5px;background:var(--bg)}
.scan.off{opacity:.55}
.lab{background:#F2F0EE;color:#11100F;border-radius:0;padding:7px 9px;font:10.5px/15px MONO;display:flex;gap:9px;align-items:center}
.kvg{display:grid;grid-template-columns:130px 1fr;gap:7px 12px;font-size:12.5px;line-height:18px}
.kvg .k{color:var(--mu)}
.ttabs{display:flex;gap:2px;border-bottom:1px solid var(--bd2)}
.ttabs div{padding:7px 10px;font-size:12.5px;color:var(--tx2);border-bottom:2px solid transparent}
.ttabs div.on{color:var(--tx);font-weight:600;border-bottom-color:var(--ac)}
.hash{font:11px/17px MONO;color:var(--tx2);background:var(--bg);padding:9px 12px;border-radius:0;border:1px solid var(--bd2)}
.pal{position:absolute;left:410px;top:110px;width:620px;background:var(--card);border:1px solid var(--bd);border-radius:0;box-shadow:var(--sh);overflow:hidden}
.pali{display:flex;align-items:center;gap:10px;padding:0 14px;height:48px;border-bottom:1px solid var(--bd2);color:var(--mu);font-size:15px}
.pi{display:flex;align-items:center;gap:10px;height:36px;padding:0 10px;border-radius:0;font-size:13px;white-space:nowrap}
.pi.on{background:var(--acb);border-left:2px solid var(--ac)}
.pi .ic{color:var(--mu)}
.pi small{color:var(--mu);font-size:12px;overflow:hidden;text-overflow:ellipsis}
.pi .ty{margin-left:auto;font-size:11px;color:var(--mu);flex:none}
.tip{position:absolute;background:#FDFCFB;color:#121110;border:1px solid #C9C1BA;font:500 11.5px/15px SANS;padding:5px 8px;border-radius:0;box-shadow:0 4px 14px rgba(0,0,0,.35);white-space:nowrap}
.f.lt .tip{background:#1D1A18;color:#FDFCFB;border:1px solid #3D3734}
.authbg{position:absolute;left:0;top:0;right:0;bottom:0;background:var(--bg);display:flex;align-items:center;justify-content:center}
.acard{width:440px;background:var(--card);border:1px solid var(--bd);border-radius:0;padding:28px;display:flex;flex-direction:column;gap:16px;box-shadow:var(--sh)}
.astage{position:absolute;left:0;top:0;right:0;bottom:0;background:var(--bg);display:flex;flex-direction:column;overflow:hidden}
.abar{height:44px;background:var(--bgd);border-bottom:1px solid var(--bd2);display:flex;align-items:center;gap:10px;padding:0 22px;flex:none}
.abody{flex:1;min-height:0;display:flex}
.aleft{width:548px;flex:none;padding:34px 46px 26px;display:flex;flex-direction:column;gap:14px;border-right:1px solid var(--bd2);background:var(--bg)}
.aright{flex:1;min-width:0;position:relative;background:var(--bgd);padding:30px 38px;display:flex;flex-direction:column;gap:16px;overflow:hidden}
.atitle{font:400 26px/32px SANS;letter-spacing:-0.025em;color:var(--tx)}
.atabs{display:flex;gap:18px;border-bottom:1px solid var(--bd2);flex:none}
.atab{padding:0 2px 9px;margin-bottom:-1px;font:500 12.5px/16px SANS;color:var(--mu);border-bottom:2px solid transparent;display:flex;align-items:center;gap:6px;white-space:nowrap}
.atab.on{color:var(--tx);font-weight:600;border-bottom-color:var(--ac)}
.snode{padding:9px 12px;border:1px solid var(--bd);background:var(--card);display:flex;align-items:center;gap:8px;font:600 10.5px/14px MONO;letter-spacing:0.05em;text-transform:uppercase;color:var(--tx2);white-space:nowrap}
.snode.on{border-color:var(--ac);background:var(--acb);color:var(--tx)}
.snode.ok{border-color:rgba(94,201,111,.45);background:var(--okb);color:var(--ok)}
.sline{flex:1;height:1px;border-top:1px dashed var(--bd);min-width:16px}
.opgrid{display:grid;grid-template-columns:1fr 1fr;gap:8px}
.optile{padding:9px 10px;border:1px solid var(--bd2);background:var(--card);display:flex;align-items:center;gap:9px;min-width:0}
.optile.on{border-color:var(--bd);border-left:2px solid var(--ac);background:var(--sel);padding-left:9px}
.aart{flex:1;min-height:0;position:relative;border:1px solid var(--bd);background:#0C0B0A;overflow:hidden;display:flex;align-items:center;justify-content:center}
.ahud{flex:none;padding:10px 14px;background:var(--card);border:1px solid var(--bd);border-left:2px solid var(--ac);display:flex;align-items:center;gap:12px}
.doc{position:absolute;left:0;top:0;right:0;bottom:0;padding:32px 40px;background:var(--bg);display:flex;flex-direction:column;gap:16px}
.doc>*{flex:none}
.dtitle{font:500 23px/29px SANS;letter-spacing:-0.02em;color:var(--tx)}
.dsub{font-size:13px;line-height:19px;color:var(--mu)}
.fcard{position:absolute;background:var(--card);border:1px solid var(--bd);border-radius:0;padding:12px 12px 10px;display:flex;flex-direction:column;gap:7px}
.fk{font:600 10.5px/14px MONO;letter-spacing:0.06em;text-transform:uppercase;color:var(--ink)}
.st{display:flex;align-items:center;gap:6px;font-size:11.5px;line-height:15px;color:var(--tx2)}
.st b{font-weight:600;color:var(--tx);font-family:MONO;font-size:11px;background:var(--rs);border:1px solid var(--bd2);border-radius:0;padding:1px 5px;white-space:nowrap}
.st .ar{color:var(--mu);flex:none}
.mx{display:flex;flex-direction:column;border:1px solid var(--bd2);border-radius:0;overflow:hidden;background:var(--card)}
.mxr{display:flex;align-items:center;min-height:30px;border-bottom:1px solid var(--bd2);font-size:12px}
.mxr:last-child{border-bottom:0}
.mxr.h{background:var(--rs);font:600 10px/13px MONO;letter-spacing:0.03em;text-transform:uppercase;color:var(--tx2)}
.mxr div{padding:0 8px;white-space:nowrap}
.yes{color:var(--ok);font-weight:600}.no{color:var(--mu)}
.swc{height:56px;border-radius:0;border:1px solid var(--bd2)}
.spec{position:absolute;font:600 10.5px/13px MONO;color:var(--ink);white-space:nowrap}
.specl{position:absolute;border-top:1px dashed var(--ink)}
"""
CSS = CSS.replace("SANS", SANS).replace("MONO", MONO)


# ── tiny HTML helpers ─────────────────────────────────────────────────────────────────────────
def esc(s):
    return str(s).replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")


def D(cls, *kids, style=""):
    s = f' style="{style}"' if style else ""
    return f'<div class="{cls}"{s}>{"".join(kids)}</div>'


def btn(label, kind="", icon=None, style=""):
    s = f' style="{style}"' if style else ""
    return f'<div class="btn {kind}"{s}>{ic(icon, 14) if icon else ""}{label}</div>'


DOTC = '<span class="dot s" style="background:currentColor"></span>'


def pill(label, kind="", dot=False):
    return f'<span class="pl {kind}">{DOTC if dot else ""}{label}</span>'


def note(kind, title, body="", icon=None, extra=""):
    icon = icon or {"wa": "triangle-alert", "da": "circle-alert", "ok": "check", "ac": "info", "": "info"}[kind]
    b = f"<br>{body}" if body else ""
    return f'<div class="note {kind}">{ic(icon, 15)}<div class="fx"><b>{title}</b>{b}</div>{extra}</div>'


def field(label, value="", ph="", state="", hint="", err="", icon=None, mono=False, right="", style=""):
    v = f'<span class="{"mono " if mono else ""}fx el">{value}</span>' if value else f'<span class="ph fx el">{ph}</span>'
    h = (f'<div class="hint da">{ic("circle-alert", 12)}{err}</div>' if err else
         f'<div class="hint {"ok" if state == "fill" else ""}">{ic("check", 12) if state == "fill" else ""}{hint}</div>' if hint else "")
    s = f' style="{style}"' if style else ""
    return (f'<div{s}><div class="lbl">{label}</div><div class="row g6"><div class="inp fx {state}{" err" if err else ""}">{v}'
            f'{ic(icon, 14, "mu") if icon else ""}</div>{right}</div>{h}</div>')


def check(label, on=False, hint="", dis=False):
    h = f'<div class="sub" style="margin-top:2px">{hint}</div>' if hint else ""
    return (f'<div class="row g8" style="align-items:flex-start{";opacity:.5" if dis else ""}"><div class="ck{" on" if on else ""}" '
            f'style="margin-top:1px">{ic("check", 11, sw=3) if on else ""}</div><div class="col"><div>{label}</div>{h}</div></div>')


def seg(items, on=0, style=""):
    s = f' style="{style}"' if style else ""
    return f'<div class="seg"{s}>' + "".join(f'<div class="{"on" if i == on else ""}">{x}</div>' for i, x in enumerate(items)) + "</div>"


def tog(label, on=True):
    return f'<div class="row g8 nw"><span class="sw{" on" if on else ""}"><i></i></span>{label}</div>'


# ── colors for the flat camera scenes ─────────────────────────────────────────────────────────
def hsl(h, s, l):
    r, g, b = colorsys.hls_to_rgb((h % 360) / 360, max(0, min(1, l / 100)), max(0, min(1, s / 100)))
    return "#%02X%02X%02X" % (round(r * 255), round(g * 255), round(b * 255))


class Rng:
    def __init__(self, seed):
        self.s = seed % 2147483647 or 7

    def __call__(self):
        self.s = self.s * 16807 % 2147483647
        return self.s / 2147483647


def seed_of(text):
    h = 2166136261
    for ch in text:
        h = ((h ^ ord(ch)) * 16777619) & 0xFFFFFFFF
    return h


# ── flat SVG camera scenes (C2 graft: architecture, not grey boxes) ───────────────────────────
def _n(v):
    return f"{v:.0f}" if abs(v - round(v)) < .05 else f"{v:.1f}"


class Scene:
    def __init__(self, seed, ir, hue):
        self.r, self.ir, self.hue, self.o = Rng(seed), ir, hue, []

    def c(self, l, h=None, s=12):
        return hsl(150, 4, l) if self.ir else hsl(self.hue if h is None else h, s, l)

    def p(self, pts, fill, op=None):
        o = f' opacity="{op}"' if op is not None else ""
        self.o.append(f'<polygon points="{" ".join(_n(x) + "," + _n(y) for x, y in pts)}" fill="{fill}"{o}/>')

    def rc(self, x, y, w, h, fill, rx=0, op=None):
        o = f' opacity="{op}"' if op is not None else ""
        r = f' rx="{_n(rx)}"' if rx else ""
        self.o.append(f'<rect x="{_n(x)}" y="{_n(y)}" width="{_n(w)}" height="{_n(h)}"{r} fill="{fill}"{o}/>')

    def ln(self, x1, y1, x2, y2, stroke, w=1, op=None):
        o = f' opacity="{op}"' if op is not None else ""
        self.o.append(f'<line x1="{_n(x1)}" y1="{_n(y1)}" x2="{_n(x2)}" y2="{_n(y2)}" stroke="{stroke}" stroke-width="{_n(w)}"{o}/>')

    def el(self, cx, cy, rx, ry, fill, op=None):
        o = f' opacity="{op}"' if op is not None else ""
        self.o.append(f'<ellipse cx="{_n(cx)}" cy="{_n(cy)}" rx="{_n(rx)}" ry="{_n(ry)}" fill="{fill}"{o}/>')

    def person(self, x, feet, h, k=0):
        r = self.r
        shirt = hsl(150, 3, 52 + r() * 26) if self.ir else hsl(r() * 360, 16, 22 + r() * 18)
        pants = hsl(150, 3, 30) if self.ir else hsl(220, 14, 14)
        skin = hsl(150, 3, 74) if self.ir else hsl(26, 30, 44)
        w = h * .26
        self.rc(x - w * .42, feet - h * .44, w * .36, h * .44, pants, w * .12)
        self.rc(x + w * .06, feet - h * .44, w * .36, h * .44, pants, w * .12)
        self.rc(x - w / 2, feet - h * .84, w, h * .46, shirt, w * .3)
        self.el(x, feet - h * .91, h * .085, h * .09, skin)
        self.el(x, feet + 1, w * .9, h * .03, "#000", .35)

    def svg(self):
        return ('<svg class="scn" viewBox="0 0 400 300" preserveAspectRatio="xMidYMid slice">'
                + "".join(self.o) + "</svg>")


def _lobby(s):
    r = s.r
    s.rc(0, 0, 400, 300, s.c(24))
    s.rc(0, 0, 400, 24, s.c(32))
    for x in (60, 170, 280):
        s.rc(x, 8, 60, 6, hsl(45, 30, 82) if not s.ir else s.c(80), 2)
    s.p([(0, 300), (400, 300), (400, 176), (0, 176)], s.c(17))
    for i in range(-5, 7):
        s.ln(200 + i * 18, 176, 200 + i * 95, 300, s.c(22), 1)
    s.ln(0, 215, 400, 215, s.c(21))
    s.ln(0, 255, 400, 255, s.c(21))
    gx = 118 + r() * 20
    s.rc(gx, 50, 168, 126, hsl(214, 30, 10) if not s.ir else s.c(9))
    for k in (0, 1, 2):
        s.rc(gx + 10 + k * 52, 120 + r() * 10, 40, 56, hsl(214, 18, 15) if not s.ir else s.c(14))
    for x in (0, 56, 112, 168):
        s.rc(gx + x - 2, 50, 4, 126, s.c(40))
    s.rc(gx - 2, 48, 172, 4, s.c(40))
    s.rc(gx - 2, 104, 172, 3, s.c(36))
    s.p([(12, 196), (104, 196), (104, 248), (12, 248)], hsl(28, 32, 30) if not s.ir else s.c(34))
    s.p([(6, 190), (110, 190), (104, 198), (12, 198)], hsl(28, 24, 44) if not s.ir else s.c(48))
    s.rc(36, 176, 26, 14, hsl(215, 15, 22) if not s.ir else s.c(30), 2)
    s.person(62, 186, 44)
    px = 326 + r() * 30
    s.rc(px - 12, 210, 24, 28, s.c(34), 3)
    for k in range(5):
        s.el(px - 14 + k * 7, 190 + (k % 2) * 8, 9, 20, hsl(140, 26, 22 + k * 2) if not s.ir else s.c(32 + k * 3))
    for k in range(1 + int(r() * 2)):
        s.person(160 + r() * 90, 236 + r() * 40, 70 + r() * 26)


def _corridor(s):
    r = s.r
    vx, vy = 196 + r() * 12, 142
    L, Rr, T, B = vx - 36, vx + 36, vy - 40, vy + 42
    s.p([(0, 0), (400, 0), (Rr, T), (L, T)], s.c(30))
    s.p([(0, 300), (400, 300), (Rr, B), (L, B)], s.c(20))
    s.p([(0, 0), (L, T), (L, B), (0, 300)], s.c(27))
    s.p([(400, 0), (Rr, T), (Rr, B), (400, 300)], s.c(24))
    s.rc(L, T, Rr - L, B - T, s.c(36))
    s.rc(vx - 12, T + 26, 24, B - T - 26, s.c(18))
    s.rc(vx - 9, T + 12, 18, 7, hsl(140, 60, 36) if not s.ir else s.c(70), 1)
    for t in (.12, .38, .62):
        def lerp(a, b, k):
            return a + (b - a) * k
        y0, y1 = lerp(0, T, t), lerp(0, T, t + .12)
        s.p([(lerp(150, vx - 6, t), y0), (lerp(250, vx + 6, t), y0), (lerp(250, vx + 6, t + .12), y1), (lerp(150, vx - 6, t + .12), y1)],
            hsl(50, 30, 86) if not s.ir else s.c(84))
    for k, t in enumerate((.18, .55)):
        x0, x1 = t * L, (t + .14) * L
        s.p([(x0, x0 / L * T + 20 + 4), (x1, x1 / L * T + 20 + 4), (x1, 300 - (300 - B) * x1 / L), (x0, 300 - (300 - B) * x0 / L)],
            hsl(30, 25, 26) if not s.ir else s.c(36))
    for t in (.3,):
        xa = 400 - (400 - Rr) * t
        xb = 400 - (400 - Rr) * (t + .16)
        s.p([(xa, T * t + 26), (xb, T * (t + .16) + 26), (xb, 300 - (300 - B) * (t + .16)), (xa, 300 - (300 - B) * t)],
            hsl(30, 25, 24) if not s.ir else s.c(34))
    s.ln(vx, B, vx, 300, s.c(26), 2)
    if r() > .3:
        s.person(vx + 20 - r() * 40, 214 + r() * 40, 64 + r() * 24)


def _parking(s):
    r = s.r
    s.rc(0, 0, 400, 300, s.c(19))
    s.p([(0, 0), (400, 0), (400, 54), (0, 70)], s.c(12))
    for k in range(9):
        x = -20 + k * 52
        s.ln(x, 92, x - 30, 160, s.c(62), 2)
        s.ln(x + 20, 210, x - 10, 300, s.c(62), 2)
    s.ln(0, 92, 400, 92, s.c(56), 2)
    s.ln(0, 182, 400, 182, s.c(30), 1)
    for k in range(7):
        if r() < .28:
            continue
        x = -4 + k * 52 + r() * 4
        hue = r() * 360
        body = s.c(30 + r() * 30) if s.ir else hsl(hue, 18, 22 + r() * 30)
        s.rc(x - 6, 100, 40, 54, body, 7)
        s.rc(x - 2, 108, 32, 13, s.c(10) if s.ir else hsl(214, 25, 12), 3)
        s.rc(x - 2, 136, 32, 10, s.c(14) if s.ir else hsl(214, 20, 16), 3)
    for k in range(6):
        if r() < .35:
            continue
        x = 6 + k * 52 + r() * 4
        body = s.c(28 + r() * 34) if s.ir else hsl(r() * 360, 18, 22 + r() * 30)
        s.rc(x, 214, 44, 66, body, 8)
        s.rc(x + 4, 226, 36, 15, s.c(10) if s.ir else hsl(214, 25, 12), 3)
        s.rc(x + 4, 258, 36, 12, s.c(14) if s.ir else hsl(214, 20, 16), 3)
    s.rc(318, 20, 4, 60, s.c(40))
    s.el(320, 22, 44, 30, s.c(70), .12)
    if r() > .4:
        s.person(120 + r() * 160, 200, 40)


def _racks(s):
    r = s.r
    vx, vy = 200 + r() * 10, 128
    s.rc(0, 0, 400, 300, s.c(26))
    s.p([(0, 300), (400, 300), (vx + 30, vy + 40), (vx - 30, vy + 40)], s.c(20))
    s.p([(vx - 8, vy + 40), (vx + 8, vy + 40), (232, 300), (168, 300)], hsl(48, 60, 40) if not s.ir else s.c(48), .25)
    for side in (-1, 1):
        x0, x1 = (0, vx - 36) if side < 0 else (400, vx + 36)
        s.p([(x0, 20), (x1, vy - 40), (x1, vy + 40), (x0, 300)], s.c(16))
        for k, v in enumerate((.08, .35, .62, .89)):
            def W(u, v=v):
                x = x0 + (x1 - x0) * u
                top, bot = 20 + (vy - 60) * u, 300 - (300 - vy - 40) * u
                return x, top + (bot - top) * v
            for i in range(6):
                u0, u1 = i / 6 + .02, (i + 1) / 6 - .02
                if r() < .2:
                    continue
                a, b = W(u0, v - .2), W(u1, v - .2)
                c, d = W(u1, v), W(u0, v)
                s.p([(a[0], a[1] + 3), (b[0], b[1] + 3), c, d],
                    s.c(30 + r() * 20) if s.ir else hsl(28 + r() * 14, 30, 24 + r() * 14))
            a, b = W(0, v), W(1, v)
            s.ln(a[0], a[1], b[0], b[1], s.c(48) if s.ir else hsl(24, 55, 38), 2)
        for u in (0, .33, .66, 1):
            x = x0 + (x1 - x0) * u
            s.ln(x, 20 + (vy - 60) * u, x, 300 - (300 - vy - 40) * u, s.c(40) if s.ir else hsl(214, 35, 30), 1.6)
    if r() > .4:
        s.person(vx - 10 + r() * 20, 230 + r() * 30, 62)
    for k in (110, 200, 290):
        s.rc(k - 18, 6, 36, 4, hsl(50, 25, 84) if not s.ir else s.c(84), 2)


def _gate(s):
    r = s.r
    s.rc(0, 0, 400, 300, s.c(10))
    s.p([(0, 128), (400, 118), (400, 300), (0, 300)], s.c(20))
    s.p([(150, 300), (330, 300), (236, 122), (206, 123)], s.c(26))
    for k in range(4):
        y = 150 + k * 40
        s.ln(225 - k * 3, y, 226 - k * 2, y + 16, s.c(60), 2)
    for k in range(18):
        x = k * 12 - 6
        s.ln(x, 78, x, 132, s.c(36), 2)
    s.ln(0, 84, 200, 82, s.c(40), 2)
    s.ln(0, 112, 200, 110, s.c(40), 2)
    s.rc(282, 84, 62, 62, s.c(30))
    s.rc(290, 96, 46, 20, s.c(62), 2, .55)
    s.p([(276, 82), (350, 82), (342, 74), (284, 74)], s.c(40))
    s.rc(250, 136, 6, 22, s.c(50))
    bx, by = 256, 140
    s.p([(bx, by - 3), (bx - 120, by - 6 - r() * 4), (bx - 120, by - 1 - r() * 4), (bx, by + 3)], s.c(84))
    for k in range(5):
        s.rc(bx - 110 + k * 22, by - 6, 10, 7, s.c(30))
    s.rc(96, 30, 4, 100, s.c(36))
    s.rc(88, 28, 22, 6, s.c(70))
    s.el(98, 40, 50, 40, s.c(70), .1)
    if r() > .3:
        x = 180 + r() * 80
        s.el(x, 262, 26, 9, s.c(36))
        s.rc(x - 26, 238, 52, 18, s.c(44), 6)
        s.person(x, 246, 50)


def _counter(s):
    r = s.r
    s.rc(0, 0, 400, 300, s.c(30))
    for k in range(3):
        y = 34 + k * 38
        s.rc(10, y, 380, 4, s.c(44))
        x = 14
        while x < 380:
            w = 8 + r() * 16
            s.rc(x, y - 18 - r() * 8, w, 18 + r() * 8 - 1, hsl(r() * 360, 26, 30 + r() * 20) if not s.ir else s.c(30 + r() * 28), 1)
            x += w + 3
    s.rc(0, 160, 400, 140, s.c(20))
    cx = 150 + r() * 40
    s.person(cx + 40, 230, 120)
    s.p([(-10, 186), (410, 186), (410, 300), (-10, 300)], hsl(28, 20, 28) if not s.ir else s.c(30))
    s.p([(-10, 178), (410, 178), (410, 190), (-10, 190)], hsl(28, 14, 46) if not s.ir else s.c(50))
    s.rc(cx - 46, 146, 50, 34, s.c(16), 3)
    s.rc(cx - 42, 150, 42, 24, hsl(200, 40, 36) if not s.ir else s.c(56), 2)
    s.rc(cx - 30, 180, 18, 4, s.c(14))
    s.rc(cx + 76, 164, 40, 16, s.c(12), 3)
    for k in range(4):
        s.rc(30 + k * 70, 220, 46, 6, s.c(24), 2)


def _door(s):
    r = s.r
    dx = 140 + r() * 40
    s.rc(0, 0, 400, 300, s.c(30, s=10))
    s.p([(0, 250), (400, 250), (400, 300), (0, 300)], s.c(20))
    s.rc(dx - 8, 56, 116, 198, s.c(46))
    s.rc(dx, 64, 100, 186, hsl(30, 22, 22) if not s.ir else s.c(26))
    for k in range(3):
        s.rc(dx + 12, 76 + k * 58, 76, 46, hsl(30, 20, 26) if not s.ir else s.c(30), 2)
    s.rc(dx + 82, 156, 10, 4, s.c(78), 2)
    s.rc(dx + 22, 30, 56, 16, hsl(214, 30, 32) if not s.ir else s.c(60), 2)
    s.rc(dx + 28, 36, 44, 4, s.c(84), 1)
    s.rc(dx - 6, 252, 112, 14, s.c(14), 2)
    s.rc(dx + 150, 120, 26, 34, s.c(22), 3)
    s.rc(dx + 156, 126, 14, 10, hsl(140, 40, 34) if not s.ir else s.c(66), 2)
    s.el(dx + 50, 16, 60, 20, s.c(80), .1)
    if r() > .5:
        s.person(dx - 40, 270, 96)


def _alley(s):
    r = s.r
    vx, vy = 214 + r() * 20, 118
    s.rc(0, 0, 400, 300, s.c(9))
    s.p([(0, 0), (vx - 30, vy - 40), (vx - 30, vy + 34), (0, 300)], s.c(24))
    s.p([(400, 0), (vx + 26, vy - 44), (vx + 26, vy + 34), (400, 300)], s.c(20))
    s.p([(0, 300), (400, 300), (vx + 26, vy + 34), (vx - 30, vy + 34)], s.c(17))
    s.rc(vx - 30, vy - 40, 56, 74, s.c(13))
    for k, t in enumerate((.08, .36, .62)):
        x0 = (vx - 30) * t
        x1 = (vx - 30) * (t + .12)
        y0a, y0b = (vy - 40) * t + 40, (vy - 40) * (t + .12) + 40
        s.p([(x0, y0a), (x1, y0b), (x1, y0b + 34 - 20 * t), (x0, y0a + 40 - 20 * t)], s.c(46 if k == 1 else 14))
    for t in (.22, .5):
        xa = 400 - (400 - vx - 26) * t
        xb = 400 - (400 - vx - 26) * (t + .1)
        s.p([(xa, 30 + (vy - 74) * t), (xb, 30 + (vy - 74) * (t + .1)), (xb, 80 + (vy - 74) * (t + .1)), (xa, 90 + (vy - 74) * t)], s.c(12))
    s.ln(14, 0, vx - 36, vy - 36, s.c(36), 3)
    s.ln(380, 40, vx + 30, vy - 20, s.c(34), 2)
    for k in range(3):
        s.el(150 + r() * 120, 230 + r() * 50, 22 + r() * 20, 4 + r() * 3, s.c(36), .7)
    if r() > .35:
        x = 300 + r() * 40
        s.el(x - 14, 268, 14, 14, s.c(12))
        s.el(x + 26, 268, 14, 14, s.c(12))
        s.p([(x - 20, 256), (x + 30, 252), (x + 20, 236), (x - 6, 240)], s.c(42))
    if r() > .4:
        s.person(vx - 10 + r() * 30, 200, 44)


_SCENES = {"lobby": _lobby, "corridor": _corridor, "parking": _parking, "racks": _racks,
           "gate": _gate, "counter": _counter, "door": _door, "alley": _alley}
_scache = {}


def scene(kind, seed, ir=False):
    key = (kind, seed, ir)
    if key not in _scache:
        r = Rng(seed)
        s = Scene(seed, ir, 18 + r() * 24 if kind in ("lobby", "counter", "door") else 208 + r() * 16)
        _SCENES[kind](s)
        _scache[key] = s.svg()
    return _scache[key]


# ── demo dataset (GROUNDING §4): 62 cameras on 10 devices at 5 sites ─────────────────────────
SITES = [("pusat", "Kantor Pusat"), ("kroya", "Cabang Kroya"), ("babakan", "Cabang Babakan"),
         ("patrol", "Cabang Patrol"), ("tuparev", "Gudang Tuparev")]
SITE = dict(SITES)
ALLCAPS = ["Live", "Rec", "Export", "PTZ", "Talk", "Alarms", "Tools"]
MODES = {
    "hikLocal": dict(brand="Hikvision", label="Hikvision Local", tr="Local", caps=ALLCAPS),
    "hikCloud": dict(brand="Hikvision", label="Hik-Connect", tr="Cloud", caps=["Live"]),
    "dahuaLocal": dict(brand="Dahua", label="Dahua Local", tr="Local", caps=ALLCAPS),
    "dahuaP2P": dict(brand="Dahua", label="Dahua P2P", tr="P2P", caps=["Live", "Rec", "Export", "PTZ", "Tools"]),
    "imou": dict(brand="Imou", label="Imou", tr="P2P", caps=["Live", "PTZ", "Talk", "Tools"]),
    "ezvizLocal": dict(brand="EZVIZ", label="EZVIZ Local", tr="Local", caps=["Live"]),
    "ezvizCloud": dict(brand="EZVIZ", label="EZVIZ Cloud", tr="Cloud", caps=["Live"]),
}
GEDUNG = ["Lobi Utama", "Resepsionis", "Koridor Lt.1", "Pintu Server", "Parkir Depan", "Gudang A", "Koridor Lt.2",
          "Ruang Rapat", "Tangga Darurat", "Lift Lt.1", "Pantry", "Kasir Utama", "Pintu Belakang", "Ruang Arsip",
          "Koridor Lt.3", "Atap Gedung", "Mushola", "Ruang Genset", "Lobi Lift Lt.2", "Halaman Samping"]
PARKIR = ["Gerbang Masuk", "Pos Satpam", "Loading Dock", "Gerbang Keluar", "Parkir Motor", "Parkir Mobil A",
          "Parkir Mobil B", "Jalur Truk", "Pagar Timur", "Pagar Utara", "Area Bongkar", "Timbangan"]
DEVICES = [
    dict(id="gedung", name="NVR Gedung A", site="pusat", mode="hikLocal", model="DS-7632NXI-K2", fw="V4.62.210",
         sn="L18652294", addr="192.168.1.64", st="ok", lat="4 ms", cams=GEDUNG),
    dict(id="parkir", name="NVR Parkir Timur", site="pusat", mode="dahuaLocal", model="DHI-NVR4216-4KS2", fw="V4.002.10",
         sn="6J0A1B7PAZ4D2E1", addr="192.168.1.108", st="ok", lat="6 ms", cams=PARKIR),
    dict(id="hikc", name="Hik-Connect Gerbang Barat", site="pusat", mode="hikCloud", model="DS-2CD2143G2-I", fw="V5.7.12",
         sn="FB8815523", addr="Hik-Connect cloud", st="ok", lat="210 ms", cams=["Hik-Connect Gerbang Barat"]),
    dict(id="kroya", name="CS KROYA", site="kroya", mode="dahuaP2P", model="DH-XVR1A08", fw="V4.001.13",
         sn="7C0031EPAZ00112", addr="P2P Direct", st="ok", lat="46 ms", cams=[f"CAM {n}" for n in range(1, 9)]),
    dict(id="patrol", name="CS PATROL", site="patrol", mode="dahuaP2P", model="DH-XVR1A08", fw="V4.001.13",
         sn="8E0194KPAZ00901", addr="P2P Relay", st="relay", lat="480 ms",
         cams=["KASIR CS PERUM", "Area Parkir", "Pintu Masuk", "Gudang Kecil", "Teras", "Ruang Tunggu", "Brankas", "Halaman"]),
    dict(id="babakan", name="CS BABAKAN", site="babakan", mode="dahuaP2P", model="DH-XVR1B10", fw="V4.001.11",
         sn="7C0031EPAZ00286", addr="P2P", st="offline", lat="",
         cams=["Kasir Babakan", "Pintu Depan", "Parkir Babakan", "Gudang Babakan", "Teras Samping", "Ruang Staf"]),
    dict(id="gudang", name="NVR Gudang Patrol", site="patrol", mode="hikLocal", model="DS-7608NXI-K1", fw="V4.61.025",
         sn="J77410336", addr="10.20.4.15", st="locked", lat="", cams=[f"CAM {n}" for n in range(1, 5)]),
    dict(id="imoub", name="Imou Gang Belakang", site="tuparev", mode="imou", model="IPC-S42FP (Ranger)", fw="V2.840.0",
         sn="9K01A2BPAG00417", addr="P2P Direct", st="ok", lat="62 ms", cams=["Imou Gang Belakang"]),
    dict(id="imoud", name="Imou Gang Depan", site="tuparev", mode="imou", model="IPC-S42FP (Ranger)", fw="V2.840.0",
         sn="9K01A2BPAG00499", addr="P2P", st="nopass", lat="", cams=["Imou Gang Depan"]),
    dict(id="ezviz", name="EZVIZ Pintu Gudang", site="tuparev", mode="ezvizLocal", model="CS-C3TN", fw="V5.3.8",
         sn="K49120077", addr="192.168.88.42", st="wrong", lat="", cams=["EZVIZ Pintu Gudang"]),
]
DEV = {d["id"]: d for d in DEVICES}
assert sum(len(d["cams"]) for d in DEVICES) == 62
ST = {  # device state -> (dot class, short label, tone)
    "ok": ("dok", "OK", "ok"), "relay": ("dwa", "Relay · slow", "wa"), "offline": ("dda", "Offline", "da"),
    "locked": ("dda", "Locked 18m", "da"), "nopass": ("dda", "No password", "da"), "wrong": ("dda", "Wrong code", "da"),
}
PTZ_NAMES = {"Parkir Depan", "Atap Gedung", "Gerbang Masuk", "Imou Gang Belakang", "Imou Gang Depan"}


def scene_of(name):
    n = name.lower()
    m = re.match(r"^cam (\d+)$", n)
    if m:
        return ["counter", "door", "parking", "alley", "racks", "corridor", "lobby", "gate"][(int(m.group(1)) - 1) % 8]
    for pat, k in ((r"pintu", "door"), (r"kasir|brankas|resepsionis|pantry", "counter"), (r"koridor|tangga|lift", "corridor"),
                   (r"gudang|loading|bongkar|arsip|genset", "racks"), (r"gang|pagar|samping|teras", "alley"),
                   (r"gerbang|jalur|pos |timbangan", "gate"), (r"parkir|halaman|atap|area", "parking")):
        if re.search(pat, n):
            return k
    return "lobby"


def cam(dev_id, name):
    d = DEV[dev_id]
    sc = scene_of(name)
    return dict(dev=d, name=name, ch=d["cams"].index(name) + 1, sc=sc, ir=sc in ("alley", "gate", "parking"),
                seed=seed_of(dev_id + name), ptz=name in PTZ_NAMES, label=name if not name.startswith("CAM ") else f"{name} · {d['name']}")


def feed(c):
    return scene(c["sc"], c["seed"], c["ir"])


# ── app shell: rail, top bar, smart drawer ────────────────────────────────────────────────────
NAV = [("live", "video", "Live wall"), ("events", "bell", "Events & alarms"), ("fleet", "server", "Devices & fleet health"),
       ("users", "users", "Users & permissions"), ("audit", "scroll-text", "Audit trail")]


def rail(active="live", fleet_n=5, hide=()):
    out = [f'<div class="logo">{LOGO}</div>']
    for k, i, _ in NAV:
        if k in hide:
            continue
        badge = f'<span class="rbn">{fleet_n}</span>' if k == "fleet" and fleet_n else ""
        ind = '<span class="rbi"></span>' if k == active else ""
        out.append(f'<div class="rb{" on" if k == active else ""}">{ind}{ic(i, 19)}{badge}</div>')
    st_on = active == "settings"
    out.append(f'<div class="sp"></div><div class="rb">{ic("keyboard", 19)}</div><div class="rb{" on" if st_on else ""}">{"<span class=\"rbi\"></span>" if st_on else ""}'
               f'{ic("settings-2", 19)}</div><div class="ver">0.2.0</div>')
    return D("rail", *out)


def pulse(att=5, calm=False):
    if calm:
        return f'<div class="pulse calm">{ic("shield-check", 14)}<span><b class="mono">62</b> cams · <b class="mono">10/10</b> OK</span></div>'
    return (f'<div class="pulse att">{ic("activity", 14)}<span><b class="mono">62</b> cams · <b class="mono">{10 - att}/10</b> OK · '
            f'<b class="mono">{att}</b> attention</span>{ic("chevron-down", 12, "mu")}</div>')


def apill(unseen=0, watching=2, paused=False):
    if paused:
        return f'<div class="apill">{ic("bell-off", 14)}Alarms paused</div>'
    u = f'<span class="cnt">{unseen}</span>' if unseen else ""
    return f'<div class="apill{" unseen" if unseen else ""}">{ic("bell", 14)}<span class="wd"></span>Alarms · {watching} NVR{u}</div>'


def grid_sw(on=3, dis=()):
    return '<div class="gsw">' + "".join(
        f'<div class="{"on" if n == on else ""}"{" style=\"opacity:.35\"" if n in dis else ""}>{grid_ic(n, 15)}</div>' for n in (1, 2, 3, 4)) + "</div>"


def topbar(left, right_extra="", att=5, unseen=0, grid=3, calm=False, avatar="DP", theme="dark", show_grid=True, pills=True, insp=None):
    th = ic("sun" if theme == "dark" else "moon", 16)
    ins = (f'<div class="ib{" on" if insp else ""}">{ic("panel-right", 17)}</div>' if insp is not None else "")
    right = (f'{right_extra}{pulse(att, calm) if pills else ""}{grid_sw(grid) if show_grid else ""}{apill(unseen) if pills else ""}'
             f'<div class="jump">{ic("search", 14)}<span class="kbd">⌘K</span></div>{ins}<div class="ib">{th}</div><div class="av">{avatar}</div>')
    return D("bar", left, '<div class="sp"></div>', right)


def live_left(tabs=("Free", "TUPAREV", "KELILING MALAM", "Lobi & Gerbang"), on=0, ctx="", drawer=True):
    t = "".join(f'<div class="vt{" on" if i == on else ""}">{ic("bookmark", 13) if x == "Lobi & Gerbang" else ""}{x}</div>' for i, x in enumerate(tabs))
    return (f'<div class="ib{" on" if drawer else ""}">{ic("panel-left-close" if drawer else "panel-left-open", 17)}</div>'
            f'<div class="tabs">{t}</div>{ctx}')


def page_left(title):
    return f'<div class="pttl">{title}</div>'


def spills(on=0, issues=5):
    ib = f'<span class="n">{issues}</span>' if issues else ""
    lab = ["Sites", f"Issues{ib}", "Healthy", "Views"]
    return '<div class="spills">' + "".join(f'<div class="{"on" if i == on else ""}">{x}</div>' for i, x in enumerate(lab)) + "</div>"


ATT_ROWS = [("babakan", "Offline · Check", "da"), ("gudang", "Locked 18m", "da"), ("imoud", "Add password", "da"),
            ("ezviz", "Wrong code", "da"), ("patrol", "Relay · slow", "wa")]


def dev_row(d, count=None, right=None, open_=False):
    dc, lab, tone = ST[d["st"]]
    rgt = right if right is not None else (f'<span class="c">{count if count is not None else len(d["cams"])}</span>' if d["st"] == "ok"
                                           else f'<span class="c {tone}">{lab}</span>')
    return (f'<div class="dvr">{ic("chevron-down" if open_ else "chevron-right", 13)}<span class="dot {dc} s"></span>'
            f'<span class="nm">{esc(d["name"])}</span><span class="mini">{MODES[d["mode"]]["tr"]}</span>{rgt}</div>')


def cam_row(name, slot=None, hl=False, dot="dok", tag=""):
    s = f'<span class="slot">{slot}</span>' if slot else ""
    return f'<div class="cr{" hl" if hl else ""}{" on" if slot else ""}"><span class="dot {dot} s"></span><span class="nm">{esc(name)}</span>{tag}{s}</div>'


def drawer(tab=0, body=None, q="", foot=True, issues=5):
    srch = f'<div class="srch">{ic("search", 14)}{"<span class=\"v\">" + q + "</span>" if q else "Filter cameras, devices, sites"}<span class="sp"></span><span class="kbd">/</span></div>'
    if body is None:
        body = default_drawer_body()
    ft = (f'<div class="dfoot row g8"><div class="btn s fx">{ic("plus", 13)}New location</div><div class="btn s">{ic("plus", 13)}Add device</div></div>'
          if foot else "")
    return D("drw", D("dh", spills(tab, issues=issues), srch), D("db", body), ft)


def default_drawer_body(slots=None, hl=None, open_dev="gedung"):
    slots = slots or {}
    pin = ('<div class="pin"><div class="gh">' + ic("triangle-alert", 13) + 'Needs attention<span class="r">5</span></div>'
           + "".join(f'<div class="dvr"><span class="dot {"dda" if t == "da" else "dwa"} s"></span><span class="nm">{esc(DEV[i]["name"])}</span>'
                     f'<span class="c {t}">{lab}</span></div>' for i, lab, t in ATT_ROWS) + "</div>")
    out = [pin, f'<div class="gh">Healthy by site<span class="r">50 live</span></div>']
    out.append(f'<div class="gh" style="padding-top:6px">{ic("building-2", 13)}Kantor Pusat<span class="r">33</span></div>')
    for d in ("gedung", "parkir", "hikc"):
        dd = DEV[d]
        out.append(dev_row(dd, open_=d == open_dev))
        if d == open_dev:
            for n in dd["cams"][:7]:
                out.append(cam_row(n, slots.get(n), hl == n))
    out.append(f'<div class="gh">{ic("building-2", 13)}Cabang Kroya<span class="r">8</span></div>')
    out.append(dev_row(DEV["kroya"]))
    out.append(f'<div class="gh">{ic("building-2", 13)}Cabang Patrol<span class="r">8 slow</span></div>')
    out.append(dev_row(DEV["patrol"], right='<span class="c wa">Relay</span>'))
    out.append(f'<div class="gh">{ic("building-2", 13)}Gudang Tuparev<span class="r">1</span></div>')
    out.append(dev_row(DEV["imoub"]))
    return "".join(out)


# ── tiles: one renderer for all 12 visual states ─────────────────────────────────────────────
OSD = "17-12-2026 22:14:07"
TOOLS = [("history", "Playback"), ("move", "PTZ"), (None, "HD"), ("zoom-in", "Zoom"), ("volume-2", "Audio"), ("mic", "Talk"), ("camera", "Snapshot")]


def hud(stats="H.264 · 704×576 · 15 fps · 384 kbps", on=(), off=(), hd="SD"):
    t = []
    for i, lab in TOOLS:
        cls = "hb" + (" w" if i is None else "") + (" on" if lab in on else "") + (" red" if lab == "Talk" and "Talk" in on else "") + (" off" if lab in off else "")
        cls = cls.replace(" on red", " red")
        t.append(f'<div class="{cls}">{ic(i, 15) if i else hd}</div>')
    return f'<div class="hud"><span class="hst">{stats}</span><div class="htools">{"".join(t)}</div></div>'


def twin(maxed=False):
    return f'<div class="twin"><div class="hb">{ic("minimize-2" if maxed else "maximize-2", 14)}</div><div class="hb">{ic("x", 14)}</div></div>'


PROB = {
    "connecting": ("", "loader-circle", "Connecting…", "Opening the stream over {tr}"),
    "reconnecting": ("wa", "refresh-cw", "Reconnecting · try 3 of 5", "The relay dropped the stream. Next try in 4 s."),
    "stalled": ("wa", "pause", "Stalled · last frame 22:13:41", "No new frames for 26 s. The connection is still open."),
    "offline": ("da", "power", "CS BABAKAN is offline", "Not seen since 21:02. The P2P server can't reach it."),
    "wrong_admin": ("da", "key-round", "Wrong username or password", "Retries paused so the device doesn't block this computer."),
    "wrong_op": ("da", "key-round", "Wrong username or password", "Retries paused. Ask an administrator to update the password."),
    "locked": ("da", "lock", "The device has blocked this computer", "Too many wrong passwords. Try again in 17:46."),
    "basic": ("wa", "shield-alert", "This camera only offers Basic sign-in", "Set RTSP authentication to Digest on the camera."),
    "recordings": ("", "film", "Recordings only", "Your role can play back this camera, not watch it live."),
    "nopass": ("da", "key-round", "No password saved", "Add the device password to start the stream."),
}
PROB_BTN = {"stalled": ("refresh-cw", "Reconnect"), "offline": ("refresh-cw", "Check now"), "wrong_admin": ("pencil", "Edit connection"),
            "locked": ("timer", "Retry after cooldown"), "basic": ("info", "How to fix"), "recordings": ("history", "Playback"),
            "nopass": ("key-round", "Add password")}
DOT_OF = {"live": "dok", "degraded": "dwa", "connecting": "dmu", "reconnecting": "dwa", "stalled": "dwa", "recordings": "dmu"}


def tile(c, st="live", sel=False, show_hud=None, hd="SD", badges="", extra="", mixed=False, tr=None, dim=False, ring="",
         stats=None, on=(), off=(), maxed=False, osd=True, tag=None):
    if c is None:
        return f'<div class="tile tpad">{extra}</div>'
    show_hud = sel if show_hud is None else show_hud
    tr = tr or MODES[c["dev"]["mode"]]["tr"]
    scn_vis = st in ("live", "degraded", "reconnecting", "stalled")
    body = []
    if scn_vis:
        op = ' style="opacity:.42"' if st in ("reconnecting",) else (' style="opacity:.55"' if st == "stalled" else "")
        body.append(f'<div{op}>{feed(c)}</div>' if op else feed(c))
    if st in PROB:
        tone, icn, t1, t2 = PROB[st]
        b = PROB_BTN.get(st)
        bt = f'<div class="vbtn">{ic(b[0], 13)}{b[1]}</div>' if b else ""
        glass = " glass" if scn_vis else ""
        body.append(f'<div class="prob {tone}{glass}">{ic(icn, 22)}<b>{t1}</b><span>{t2.format(tr=tr)}</span>{bt}</div>')
    dot = DOT_OF.get(st, "dda")
    tg = tag if tag is not None else (f'<span class="tg br">{MODES[c["dev"]["mode"]]["brand"]}</span>' if mixed else "")
    stream = f'<span class="tg">{hd}</span>' if st in ("live", "degraded") else ""
    body.append(f'<div class="ttop"><span class="dot {dot} s"></span><span class="tname">{esc(c["label"])}</span>{tg}{stream}</div>')
    if badges:
        body.append(f'<div class="tbdg">{badges}</div>')
    if osd and scn_vis and not show_hud:
        body.append(f'<div class="osd">{OSD}</div>')
    body.append(extra)
    if show_hud and st in ("live", "degraded"):
        body.append(hud(stats or f"H.264 · {'1920×1080' if hd == 'HD' else '704×576'} · 15 fps · {'2.1 Mbps' if hd == 'HD' else '384 kbps'}", on, off, hd))
    if sel or show_hud:
        body.append(twin(maxed))
    if sel:
        body.append(f'<div class="ring {ring}"></div>')
    elif ring:
        body.append(f'<div class="ring {ring}"></div>')
    return f'<div class="tile">{"".join(body)}</div>'


def empty_tile(locked=False, sel=False, label=None):
    if sel:
        return ('<div class="tile tpad"><div class="temp sel">' + ic("plus", 18) +
                '<b>Slot 9 selected</b><span>Double-click a camera in the drawer, or drag one here</span></div></div>')
    if locked:
        return '<div class="tile tpad"><div class="temp">' + ic("lock", 16) + f'<b>{label or "Empty"}</b><span>Unlock the view to place a camera</span></div></div>'
    return '<div class="tile tpad"><div class="temp">' + ic("plus", 16) + f'<b>{label or "Empty slot"}</b><span>Drag a camera here</span></div></div>'


def ptz_pad(right=True, label="PTZ · Imou Gang Belakang"):
    cells = ["", ic("arrow-up", 13), "", ic("arrow-left", 13), "HOME", ic("arrow-right", 13), "", ic("arrow-down", 13), ""]
    g = "".join(f'<div class="{"k" if x else ""}">{x}</div>' for x in cells)
    return (f'<div class="pad{" r" if right else ""}"><span class="plbl">{label}</span><div class="pad3">{g}</div>'
            f'<div class="zc">{ic("plus", 13)}{ic("minus", 13)}</div></div>')


def pan_pad():
    cells = ["", ic("arrow-up", 13), "", ic("arrow-left", 13), ic("move", 13), ic("arrow-right", 13), "", ic("arrow-down", 13), ""]
    g = "".join(f'<div class="{"k" if x else ""}">{x}</div>' for x in cells)
    return f'<div class="pad" style="left:calc(50% - 44px)"><span class="plbl">Digital zoom · pan</span><div class="pad3">{g}</div></div>'


def wall(tiles, cols=3, rows=None):
    rows = rows or cols
    return D("wall", *tiles, style=f"grid-template-columns:repeat({cols},1fr);grid-template-rows:repeat({rows},1fr)")


def main(*kids, left=324, right=0):
    return D("main", *kids, style=f"left:{left}px;right:{right}px")


# ── side panels: inspector, attention, playback drawer ───────────────────────────────────────
def spark(w=268, h=44, seed=3, color="#5EC96F"):
    r = Rng(seed)
    pts, y = [], h * .55
    for i in range(41):
        y = max(6, min(h - 4, y + (r() - .5) * 9))
        pts.append(f"{i * w / 40:.0f},{y:.0f}")
    return (f'<svg width="{w}" height="{h}" viewBox="0 0 {w} {h}" style="display:block">'
            f'<line x1="0" y1="{h - 1}" x2="{w}" y2="{h - 1}" stroke="currentColor" stroke-opacity=".25"/>'
            f'<polyline points="{" ".join(pts)}" fill="none" stroke="{color}" stroke-width="1.6"/></svg>')


def inspector(c, talk=False, audio=True, zoom=1, ptz=True, role="owner"):
    d = c["dev"]
    head = (f'<div class="blk"><div class="row g8"><span class="dot dok"></span><div class="fx"><div class="h2 el">{esc(c["label"])}</div>'
            f'<div class="sub el">{SITE[d["site"]]} · {esc(d["name"])} · CH {c["ch"]}</div></div><div class="ib">{ic("x", 15)}</div></div>'
            f'<div class="row g6" style="margin-top:11px">{btn("Playback", "p s fx", "history")}{btn("Details", "s fx", "info")}</div></div>')
    q = [("volume-2", "Audio", "ac" if audio else ""), ("mic", "Talk 1:42" if talk else "Talk", "on" if talk else ""),
         ("camera", "Snapshot", ""), ("zoom-in", f"Zoom {zoom}×", "ac" if zoom > 1 else ""), ("move", "PTZ", "ac" if ptz else ""),
         ("download", "Export", "")]
    quick = '<div class="agrid">' + "".join(f'<div class="{k}">{ic(i, 16)}{l}</div>' for i, l, k in q) + "</div>"
    wheel = ('<div class="wheel">'
             f'<div style="left:47px;top:4px">{ic("arrow-up", 16)}</div>'
             f'<div style="left:47px;top:90px">{ic("arrow-down", 16)}</div><div style="left:4px;top:47px">{ic("arrow-left", 16)}</div>'
             f'<div style="left:90px;top:47px">{ic("arrow-right", 16)}</div><div style="left:42px;top:42px;width:40px;height:40px;border-radius:0;'
             f'background:var(--card);border:1px solid var(--bd);font:600 10px/40px MONO">HOME</div></div>')
    ptzb = (f'<div class="blk"><div class="ulab">PTZ</div><div class="row g16">{wheel}<div class="col g6 fx">'
            f'<div class="row g6"><div class="btn s fx">{ic("plus", 13)}Zoom</div><div class="btn s fx">{ic("minus", 13)}</div></div>'
            f'<div class="sub">Speed</div>{seg(["1", "3", "5"], 1)}<div class="sub">Presets</div><div class="row g4 wrap">'
            + "".join(f'<span class="chip">{p}</span>' for p in ("Gerbang", "Jalan", "Pagar")) + '</div></div></div></div>') if ptz else ""
    hz = f'<div class="blk"><div class="ulab">Digital zoom</div>{seg(["1×", "2×", "4×"], {1: 0, 2: 1, 4: 2}[zoom], "width:100%")}</div>'
    health = (f'<div class="blk"><div class="row"><div class="ulab" style="margin:0">Stream health</div><span class="sp"></span>{pill("Good", "ok", True)}</div>'
              f'<div class="mu" style="margin:8px 0 6px">{spark()}</div>'
              + "".join(f'<div class="kv"><span>{k}</span><span class="mono">{v}</span></div>' for k, v in
                        (("Transport", f'{MODES[d["mode"]]["tr"]} · {d["addr"]}'), ("Latency", d["lat"] or "–"), ("Bitrate", "384 kbps · SD"),
                         ("Resolution", "704×576 · 15 fps"), ("Clock offset", "+0.4 s")))
              + f'<div class="btn s w" style="margin-top:8px">{ic("activity", 13)}Connection diagnostics</div></div>')
    return D("insp", head, f'<div class="blk"><div class="ulab">Quick controls</div>{quick}</div>', hz, ptzb, health)


def attention(sel=None):
    def card(d, tone, title, p, acts, extra=""):
        dd = DEV[d]
        return (f'<div class="atc{" wa" if tone == "wa" else ""}"><div class="row g8"><span class="dot {"dwa" if tone == "wa" else "dda"} s"></span>'
                f'<b class="fx el">{esc(dd["name"])}</b><span class="mini">{MODES[dd["mode"]]["label"]}</span></div>'
                f'<div class="row g6" style="margin-top:6px"><span class="{tone} b sm">{title}</span><span class="sub">· {SITE[dd["site"]]} · {len(dd["cams"])} cam</span></div>'
                f'<p>{p}</p>{extra}<div class="row g6">{acts}</div></div>')
    cards = [
        card("gudang", "da", "Blocked this computer · 17:46 left",
             "Too many wrong passwords. Every retry restarts the device's 30-minute timer, so checks are paused until it unblocks.",
             btn("Fix password", "s p", "pencil") + btn("Check in 17:46", "s off", "timer") + '<span class="sp"></span>' + pill("Lockout shield", "da"),
             note("da", "Lockout shield is on", "Wizard, Edit, Check all and Playback won't send this password again until 22:32.", "shield-alert") .replace('class="note da"', 'class="note da" style="margin-bottom:9px"')),
        card("babakan", "da", "Offline since 21:02",
             "The P2P server can't reach the recorder at Cabang Babakan. Check its power and internet, then check again.",
             btn("Check now", "s p", "refresh-cw") + btn("Edit connection", "s", "pencil") + '<span class="sp"></span>' + btn("Hide 1 h", "s g")),
        card("ezviz", "da", "The verification code was rejected",
             "The code is the 6 capital letters on the camera label. 2 tries left before the camera blocks this computer.",
             btn("Try code", "s p", "check") + btn("Scan label", "s", "qr-code"),
             '<div class="inp foc" style="margin-bottom:9px"><span class="mono">ABCDE</span><span class="mono mu">F</span><span class="sp"></span><span class="sub">2 tries left</span></div>'),
        card("imoud", "da", "No password saved",
             "Add the safety code printed on the camera label, or scan the label QR to fill it in.",
             btn("Add password", "s p", "key-round") + btn("Scan label QR", "s", "qr-code")),
        card("patrol", "wa", "Relay · slow (480 ms, SD only)",
             "Direct P2P failed, so video goes through the cloud relay. Live works; playback loads slower.",
             btn("Retry direct", "s", "refresh-cw") + btn("Details", "s g")),
    ]
    head = (f'<div class="row g8" style="padding:13px 14px 4px"><div class="h2">Needs attention</div>{pill("5", "wa")}<span class="sp"></span>'
            f'{btn("Check all (4)", "s", "refresh-cw")}<div class="ib">{ic("x", 15)}</div></div>'
            f'<div class="sub" style="padding:0 14px 10px">5 of 10 devices · 12 cameras dark · 7 slow. The wall keeps playing behind this panel.</div>')
    return D("attn", head, D("col g10", *cards, style="padding:0 12px 12px;overflow:hidden"))


SEG_COL = {"c": "#5C7085", "m": "#EDAA3B", "a": "#FF7A70"}


def timeline(head=62, hover=None, segs=None, in_out=None, h=70):
    segs = segs or [("c", 0, 21), ("m", 21, 24), ("c", 24, 46), ("a", 46, 47.5), ("c", 47.5, 60), ("m", 60, 64), ("c", 64, 71),
                    ("c", 76, 92), ("m", 92, 95), ("c", 95, 100)]
    out = []
    for k, a, b in segs:
        top = {"c": 30, "m": 18, "a": 8}[k]
        out.append(f'<div class="tls" style="left:{a}%;width:{b - a}%;top:{top}px;height:{h - 20 - top}px;background:{SEG_COL[k]}"></div>')
    out.append(f'<div class="tls" style="left:71%;width:5%;top:46px;height:4px;background:transparent;border-top:1px dashed var(--mu)"></div>')
    for i, t in enumerate(("21:00", "21:10", "21:20", "21:30", "21:40", "21:50", "22:00")):
        out.append(f'<div class="tlk" style="left:{i * 100 / 6:.2f}%"><span>{t}</span></div>')
    if in_out:
        a, b = in_out
        out.append(f'<div class="tls" style="left:{a}%;width:{b - a}%;top:0;bottom:0;background:var(--acb);border-left:2px solid var(--ink);border-right:2px solid var(--ink)"></div>')
    out.append(f'<div class="tlhead" style="left:{head}%"></div>')
    if hover:
        out.append(f'<div class="tlhv" style="left:{hover[0]}%"><span>{hover[1]}</span></div>')
    return f'<div class="tl" style="height:{h}px">{"".join(out)}</div>'


def thumbs(c, cur=3, states=None):
    states = states or {}
    out = []
    for i in range(8):
        t = f"21:{i * 7 + 3:02d}"
        st = states.get(i, "")
        if st == "gap":
            out.append(f'<div class="th gap">No recording<time>{t}</time></div>')
        elif st == "fail":
            out.append(f'<div class="th fail">{ic("triangle-alert", 13)}<time>{t}</time></div>')
        elif st == "load":
            out.append(f'<div class="th load">{ic("loader-circle", 14)}<time>{t}</time></div>')
        else:
            sc = scene(c["sc"], c["seed"] + i * 7, c["ir"])
            out.append(f'<div class="th{" cur" if i == cur else ""}">{sc}<time>{t}</time></div>')
    return f'<div class="thumbs">{"".join(out)}</div>'


def legend():
    return ('<div class="row g6">' + "".join(f'<span class="kp on"><i style="background:{SEG_COL[k]}"></i>{l}</span>'
                                             for k, l in (("c", "Continuous"), ("m", "Motion"), ("a", "Alarm"))) + "</div>")


def pb_head(c, mode="Single camera", sync=False, playing=True):
    d = c["dev"]
    return (f'<div class="pbh"><div class="camsw"><div class="ib">{ic("chevron-left", 15)}</div><div class="nm">{esc(c["label"])}'
            f'</div><div class="ib">{ic("chevron-right", 15)}</div></div>'
            f'<div class="btn s">{ic("calendar", 13)}17 Dec 2026{ic("chevron-down", 12)}</div>'
            f'{seg(["1 h", "6 h", "24 h"], 0)}<div class="vs"></div>'
            f'<div class="ib">{ic("chevron-left", 16)}</div><div class="ib on">{ic("pause" if playing else "play", 16)}</div><div class="ib">{ic("chevron-right", 16)}</div>'
            f'<span class="chipc">1×{ic("chevron-down", 12)}</span><span class="mono b" style="font-size:13px">21:43:26</span>'
            f'<span class="sp"></span><span class="chipc ed">{ic("film" if not sync else "grid-2x2", 13)}{mode}</span>'
            f'{"" if sync else btn("Sync wall", "s", "grid-2x2")}{btn("Back to live", "s", "video")}<div class="ib">{ic("x", 15)}</div></div>')


def pb_drawer(c, side, mode="Single camera", sync=False, head=62, hover=(66, "21:39:40"), in_out=None, tstates=None, top=""):
    return D("pb", pb_head(c, mode, sync),
             f'<div class="row" style="flex:1;min-height:0;align-items:stretch">'
             f'<div class="pbm">{top}{thumbs(c, 3, tstates)}<div class="row">{legend()}<span class="sp"></span><span class="sub">Drag to scrub · scroll to zoom · I / O set export range</span></div>'
             f'{timeline(head, hover, in_out=in_out)}</div><div class="pbs">{side}</div></div>')


def export_side(state="idle"):
    rng = (f'<div class="pbsec"><div class="row g8"><div class="h2">Export clip</div><span class="sp"></span>{pill("MP4 · H.264", "")}</div>'
           f'<div class="row g8" style="margin-top:9px">{field("In", "21:39:40", mono=True, style="flex:1")}{field("Out", "21:44:40", mono=True, style="flex:1")}</div>'
           f'<div class="row g6" style="margin-top:8px">' + "".join(f'<span class="chip{" on" if x == "5 min" else ""}">{x}</span>' for x in ("30 s", "1 min", "5 min", "15 min", "Custom")) +
           f'<span class="sp"></span>{btn("Export", "s p" if state == "idle" else "s off", "download")}</div></div>')
    if state == "idle":
        recs = "".join(f'<div class="rec"><i style="background:{SEG_COL[k]}"></i><span class="mono">{t}</span><span class="t2">{l}</span><span class="sp"></span>'
                       f'<span class="mono mu">{d}</span><div class="ib">{ic("play", 13)}</div></div>'
                       for k, t, l, d in (("a", "21:46:12", "Alarm · line crossing", "0:42"), ("m", "21:36:04", "Motion", "2:10"),
                                          ("c", "21:24:00", "Continuous", "21:20"), ("m", "21:12:40", "Motion", "1:05"), ("c", "21:00:00", "Continuous", "12:40")))
        return rng + f'<div class="gh" style="padding:9px 12px 4px">Recordings in view<span class="r">5</span></div>' + recs
    prog = (f'<div class="pbsec col g8"><div class="prog"><div class="row g8">{ic("loader-circle", 14, "ink")}<b>Lobi Utama · 21:39:40–21:44:40</b>'
            f'<span class="sp"></span><span class="mono">64%</span></div><div class="pbar"><i style="width:64%"></i></div>'
            f'<div class="row sub" style="margin-top:6px"><span>Downloading from NVR Gedung A · 41 MB of 64 MB</span><span class="sp"></span><span class="btn lk" style="height:16px;font-size:11.5px">Cancel</span></div></div>'
            f'<div class="prog dn"><div class="row g8">{ic("check", 14, "ok")}<b class="nw">Gerbang Masuk · 21:10–21:15</b>{pill("SHA-256 verified", "ok")}<span class="sp"></span>{btn("Open", "s g", "folder-open")}</div>'
            f'<div class="hash" style="margin-top:7px;background:var(--card)">SHA-256 9f2c41e0 7b3ad915 c08e66f2 1a47b0d3 …<br>'
            f'GerbangMasuk_20261217_2110.mp4 · 58.4 MB</div></div></div>')
    short = (f'<div class="pbsec row g8"><div class="h2">Export clip</div><span class="mono sm t2">21:39:40 → 21:44:40 · 5 min</span>'
             f'<span class="sp"></span>{pill("MP4 · H.264")}</div>')
    return short + prog


def dlg(x, y, w, h, title, body, foot="", icon=None, steps="", sub=""):
    i = ic(icon, 18, "mu") if icon else ""
    st = f'<div class="steps">{steps}</div>' if steps else '<span class="sp"></span>'
    sb = f'<div class="sub">{sub}</div>' if sub else ""
    f = f'<div class="mf">{foot}</div>' if foot else ""
    return (f'<div class="dlg" style="left:{x}px;top:{y}px;width:{w}px;height:{h}px"><div class="mh">{i}<div class="col"><h2>{title}</h2>{sb}</div>{st}'
            f'<div class="ib">{ic("x", 15)}</div></div><div class="mb" style="flex:1;min-height:0;overflow:hidden">{body}</div>{f}</div>')


def steps(on, labels=("Brand", "Connect", "Review")):
    out = []
    for i, l in enumerate(labels, 1):
        cls = "on" if i == on else ("dn" if i < on else "")
        out.append(f'<span class="{cls}"><i>{ic("check", 10, sw=3) if i < on else i}</i>{l}</span>')
    return f'{ic("chevron-right", 12)}'.join(out)


def pop(x, y, w, inner, h=None):
    hh = f"height:{h}px;" if h else ""
    return f'<div class="pop" style="left:{x}px;top:{y}px;width:{w}px;{hh}">{inner}</div>'


def toast(title, sub="", al=False, icon="bell", acts=""):
    return (f'<div class="toast{" al" if al else ""}"><div class="row g8" style="align-items:flex-start">{ic(icon, 15, "da" if al else "mu")}'
            f'<div class="fx"><b>{title}</b><div class="sm">{sub}</div>{acts}</div>{ic("x", 13, "mu")}</div></div>')


def tipx(x, y, text):
    return f'<div class="tip" style="left:{x}px;top:{y}px">{text}</div>'


# ── frame registry ────────────────────────────────────────────────────────────────────────────
PAGES = [
    ("P00_flows", "00 · Product Overview & Flows", "High-level product flows, who can do what (RBAC), supported camera brands, and improvements over the legacy UI."),
    ("P01_design_system", "01 · Design System & Tile States", "Dark-first and light-mode color tokens, typography scale, core UI components, and all 12 camera tile visual states."),
    ("P02_auth", "02 · First-Time Setup & Daily Sign-In", "Initial workstation claim, .uvms backup restore, daily shift sign-in, 12-hour session timeout, and keyring fallback."),
    ("P03_live", "03 · Live Monitoring Workspace", "Role-aware empty states, 3x3 control-room wall, fleet attention drawer, camera inspector, patrol tour, palette, and shortcuts."),
    ("P04_playback", "04 · Playback, Sync & MP4 Export", "One unified rec.position playhead driving single-camera review, synchronized multi-camera playback, and MP4 export."),
    ("P05_devices", "05 · Devices, Wizard & Fleet Recovery", "Fleet health hub, 3-step Add Device wizard (QR, SmartPSS XML batch, Lockout Shield, Review), and device/camera editors."),
    ("P06_events", "06 · Events & Live Alarms", "Global top-bar alarm popover, max-3 non-blocking toast stack, live recorder watch, and instant recorded-event search."),
    ("P07_admin", "07 · Users, Audit Trail, System & Backup", "Per-site RBAC permission matrix, tamper-evident audit chain, unobstructed System Settings, .uvms migration, updater, and confirms."),
]
SECTION_PERSONAS = {
    "P00_flows": "FOR: Product, Stakeholders & New Engineers",
    "P01_design_system": "FOR: UI/UX Designers & Frontend Developers",
    "P02_auth": "FOR: System Owner & Daily Operators",
    "P03_live": "FOR: 24/7 Control-Room Operators",
    "P04_playback": "FOR: Operators & Incident Supervisors",
    "P05_devices": "FOR: Administrators & Field Technicians",
    "P06_events": "FOR: Control-Room Operators & Supervisors",
    "P07_admin": "FOR: System Owner & Administrators",
}
PAGE_NAME = {k: n for k, n, _ in PAGES}
FRAMES = []


def frame(page, title, body, cap="", light=False):
    FRAMES.append(dict(page=page, title=title, cap=cap,
                       html=f'<div class="f{" lt" if light else ""}" data-page="{PAGE_NAME[page]}" data-name="{esc(title)}">{body}</div>'))


def G(dev, name):
    return cam(dev, name)


def live_frame(tiles, cols=3, rows=None, drawer_html=None, tabs_on=0, ctx="", att=5, unseen=0, grid=3, right="", right_w=0,
               overlay="", drawer_open=True, pb="", top="", theme="dark", insp=None, bar_extra="", calm=False, avatar="DP", pills=True, show_grid=True):
    left = 324 if drawer_open else 52
    d = (drawer_html if drawer_html is not None else drawer()) if drawer_open else ""
    w = wall(tiles, cols, rows) if tiles is not None else ""
    return (rail("live", 0 if calm else att) + topbar(live_left(on=tabs_on, ctx=ctx, drawer=drawer_open), bar_extra, att, unseen, grid, calm, avatar, theme,
                                                     show_grid, pills, insp) + d + main(top, w, pb, left=left, right=right_w) + right + overlay)


FREE = [("gedung", "Lobi Utama"), ("gedung", "Resepsionis"), ("gedung", "Parkir Depan"), ("parkir", "Gerbang Masuk"), ("kroya", "CAM 3"),
        ("patrol", "KASIR CS PERUM"), ("babakan", "Kasir Babakan"), ("imoub", "Imou Gang Belakang")]
FREE_SLOTS = {"Lobi Utama": 1, "Resepsionis": 2, "Parkir Depan": 3}


def free_tiles(sel=0, sel_hud=True, ring="", empty_sel=False, extra=None, states=None, on=()):
    extra, states = extra or {}, states or {}
    out = []
    for i, (dv, n) in enumerate(FREE):
        c = G(dv, n)
        st = states.get(i, "offline" if dv == "babakan" else ("degraded" if dv == "patrol" else "live"))
        b = '<span class="bdg amb">' + ic("radio", 11) + 'Relay · 480 ms</span>' if dv == "patrol" else ""
        out.append(tile(c, st, sel=i == sel, show_hud=(i == sel and sel_hud), badges=b, extra=extra.get(i, ""), ring=ring if i == sel else "", on=on if i == sel else ()))
    out.append(empty_tile(sel=empty_sel))
    return out


# ═════════════════════════════ 03 · Live Workspace ═════════════════════════════════════════════
def views_drawer(on="TUPAREV"):
    rows = [("TUPAREV", "3 cameras · auto 2×2 · mixed brands", "lock", "folder-open"),
            ("KASIR & PINTU", "10 cameras · auto 4×4", "lock", "folder-open"),
            ("KELILING MALAM", "20 cameras · 2 pages · tour 10 s", "lock", "folder-open")]
    out = [f'<div class="gh">Locations<span class="r">3</span></div>']
    for n, s, lk, i in rows:
        out.append(f'<div class="loc{" on" if n == on else ""}">{ic(i, 16)}<div class="fx"><div class="b el">{n}</div><div class="sub el">{s}</div></div>{ic(lk, 13, "mu")}</div>')
    out.append(f'<div class="gh">Saved layouts<span class="r">1</span></div>')
    out.append(f'<div class="loc">{ic("bookmark", 16)}<div class="fx"><div class="b el">Lobi &amp; Gerbang</div><div class="sub el">4 cameras · 2×2 · Shared</div></div>{ic("lock", 13, "mu")}</div>')
    out.append(f'<div class="note" style="margin:12px 4px 0">{ic("info", 15)}<div class="fx">A <b>location</b> lists cameras and sizes its own grid. '
               f'A <b>layout</b> pins cameras to slots. Both open locked; unlock to edit, then Save or Discard.</div></div>')
    return "".join(out)


def f03():
    P = "P03_live"
    empty_d = (f'<div class="col g10" style="padding:40px 16px;align-items:center;text-align:center">{ic("server", 26, "mu")}<b>No devices yet</b>'
               f'<div class="sub">Sites and locations appear here once a recorder is added.</div>{btn("Add device", "s p", "plus")}</div>')
    bar_x = f'<div class="pulse">{ic("activity", 14, "mu")}<span><b class="mono">0</b> cams · no devices yet</span></div>'

    # 03.1 admin onboarding empty state (pure single state)
    onboard = (f'<div class="card" style="position:absolute;left:286px;top:170px;width:540px;padding:28px 30px;display:flex;flex-direction:column;gap:16px">'
               f'<div class="row g10"><div class="ib" style="background:var(--acb);color:var(--ink);width:38px;height:38px">{ic("server", 20)}</div>'
               f'<div><div class="h1">Add your first recorder</div><div class="sub">You are the IT / System owner. Nothing is connected yet.</div></div></div>'
               + "".join(f'<div class="row g10" style="align-items:flex-start"><span class="slot" style="margin-top:1px">{i}</span><div><b>{t}</b><div class="sub">{s}</div></div></div>'
                         for i, t, s in ((1, "Add a device", "Hikvision, Dahua, Imou or EZVIZ. Local address, serial number (P2P) or label QR."),
                                         (2, "Pick the cameras to show", "Every channel is found for you; untick the ones you don't need."),
                                         (3, "Group them into locations", "A location fills its own grid. Share it with your operators.")))
               + f'<div class="row g6">' + "".join(f'<span class="chip">{b}</span>' for b in ("Hikvision", "Dahua", "Imou", "EZVIZ")) + '<span class="chip off">Generic RTSP</span></div>'
               f'<div class="row g8">{btn("Add device", "p", "plus")}{btn("Import setup file (.uvms)", "", "upload")}{btn("Scan this network", "g", "radio")}</div></div>')
    body_01 = (rail("live", 0) + topbar(live_left(tabs=("Free",)), bar_x, pills=False, grid=3) + drawer(0, empty_d, foot=False, issues=0)
               + main('<div style="position:relative;flex:1">' + onboard + "</div>", left=324))
    frame(P, "03.1 · Empty State — First Run (Owner & Admin)", body_01,
          "What an Administrator or System owner sees right after setup before adding any recorder: clear 3-step onboarding and .uvms import shortcut.")

    # 03.2 operator no shared cameras state (pure single state)
    op_drawer = (f'<div class="col g10" style="padding:44px 18px;align-items:center;text-align:center">{ic("video", 26, "mu")}<b>No cameras shared</b>'
                 f'<div class="sub">Assigned sites will appear here automatically without signing out.</div></div>')
    opv = (f'<div class="card" style="position:absolute;left:316px;top:240px;width:480px;padding:26px 28px;display:flex;flex-direction:column;gap:14px">'
           f'<div class="row g8">{pill("Operator view", "ac")}<span class="sub">Rina Kurniawati · Operator</span></div>'
           f'<div class="row g10">{ic("video", 22, "mu")}<div class="h1">No cameras are shared with you yet</div></div>'
           f'<div class="t2 sm" style="line-height:19px">Ask an administrator to add a recorder or grant access to a site. Cameras appear here immediately; no sign-out required.</div>'
           f'<div class="note">{ic("lock", 14)}<div>Role ceiling: Live view · Recordings · Snapshot. Fleet setup and user pages stay hidden.</div></div>'
           f'<div class="row g8">{btn("Copy request for admin", "p", "copy")}{btn("Sign out", "g", "log-out")}</div></div>')
    body_02 = (rail("live", 0, hide=("fleet", "users", "audit"))
               + topbar(live_left(tabs=("Free",)), bar_x, pills=False, grid=3, avatar="RK")
               + drawer(0, op_drawer, foot=False, issues=0)
               + main('<div style="position:relative;flex:1">' + opv + "</div>", left=324))
    frame(P, "03.2 · Empty State — No Shared Cameras (Operator View)", body_02,
          "What an Operator sees when no cameras or sites are assigned yet: restricted rail, calm explanation, and one-click admin request instead of empty boxes.")

    # 03.3 live wall (with Right-Inspector button visible via insp=False)
    frame(P, "03.3 · Live Wall 3x3 Dark (Default Control Room)",
          live_frame(free_tiles(0), drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")), insp=False),
          "Primary 3×3 workspace after sign-in: one 48 px bar (views, bounded pulse, grid, alarms, ⌘K, inspector toggle) maximizes video area.")

    # 03.4 attention drawer
    att_tiles = free_tiles(-1)
    att_tiles[6] = tile(G("babakan", "Kasir Babakan"), "offline", ring="red dash")
    frame(P, "03.4 · Fleet Attention Drawer Open (5 Issues, Inline Fix)",
          live_frame(att_tiles, drawer_html=drawer(0, default_drawer_body(FREE_SLOTS)), right=attention(), insp=False),
          "Clicking the topbar attention pill opens a non-modal drawer isolating only unhealthy devices while all working cameras keep playing.")

    # 03.5 inspector
    t4 = free_tiles(2, extra={2: ptz_pad(label="PTZ · speed 3")}, on=("PTZ", "Audio"))
    frame(P, "03.5 · Selected-Camera Inspector Open (PTZ + Stream Health)",
          live_frame(t4, drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Parkir Depan")), right=inspector(G("gedung", "Parkir Depan"), zoom=1),
                     right_w=300, insp=True),
          "Right inspector (toggled from the topbar icon or keyboard W) houses PTZ wheel, digital zoom, and live stream telemetry for the selected camera.")

    # 03.6 TUPAREV
    talk_b = f'<span class="bdg red">{ic("mic", 11)}Talk 1:42</span><span class="bdg">{ic("move", 11)}PTZ</span>'
    tt = [tile(G("imoub", "Imou Gang Belakang"), "live", sel=True, mixed=True, badges=talk_b, ring="red", on=("Talk", "PTZ", "Audio"),
               extra=ptz_pad(label="PTZ · speed 3")),
          tile(G("imoud", "Imou Gang Depan"), "nopass", mixed=True),
          tile(G("kroya", "CAM 4"), "live", mixed=True, badges='<span class="bdg acc">' + ic("zoom-in", 11) + '2×</span>', extra=pan_pad()),
          empty_tile(locked=True, label="Location has 3 cameras")]
    ctx = (f'<div class="vs" style="margin:0 4px"></div><span class="chipc">{ic("lock", 13)}Locked</span>'
           f'<span class="chipc dis">{ic("timer", 13)}Tour</span>')
    tip = tipx(548, 50, "Tour: next page every 10 s on multi-page locations.<br>TUPAREV fits one page, so Tour is off. Talk, PTZ,<br>playback, dialogs and maximize pause it.")
    frame(P, "03.6 · Location TUPAREV + Patrol Tour + Talk Countdown + Zoom",
          live_frame(tt, 2, drawer_html=drawer(3, views_drawer()), tabs_on=1, ctx=ctx, grid=2, overlay=tip, insp=False),
          "Mixed-brand curated locations show vendor tags clearly. Active 2-way Talk shows a red perimeter ring and 2:00 auto-stop countdown.")

    # 03.7 maximize + palette
    mx = tile(G("gedung", "Lobi Utama"), "live", sel=True, hd="HD", maxed=True,
              badges=f'<span class="bdg acc">{ic("maximize-2", 11)}1×1 · 8 others kept</span><span class="bdg">Esc or double-click to restore</span>')
    pal = ('<div class="scrim" style="background:rgba(4,6,8,.45)"></div><div class="pal">'
           f'<div class="pali">{ic("search", 17)}<span style="color:var(--tx)">gud</span><span style="width:1px;height:18px;background:var(--ink)"></span>'
           f'<span class="sp"></span><span class="kbd">esc</span></div><div style="padding:6px">'
           + '<div class="gh" style="padding:6px 8px 4px">Cameras</div>'
           + "".join(f'<div class="pi{" on" if i == 0 else ""}">{ic("video", 15)}<span>{n}</span><small>{s}</small><span class="ty">{t}</span></div>'
                     for i, (n, s, t) in enumerate((("Gudang A", "NVR Gedung A · Kantor Pusat", "↵ place in slot 1"),
                                                    ("Gudang Kecil", "CS PATROL · relay, SD only", "Camera"),
                                                    ("Gudang Babakan", "CS BABAKAN · offline", "Camera"))))
           + '<div class="gh" style="padding:8px 8px 4px">Devices &amp; locations</div>'
           + f'<div class="pi">{ic("server", 15)}<span>NVR Gudang Patrol</span><small class="da">Blocked this computer · 17:46</small><span class="ty">Device</span></div>'
           + f'<div class="pi">{ic("building-2", 15)}<span>Gudang Tuparev</span><small>Site · 3 devices · 3 cameras</small><span class="ty">Site</span></div>'
           + '<div class="gh" style="padding:8px 8px 4px">Actions</div>'
           + f'<div class="pi">{ic("history", 15)}<span>Open playback</span><small>Gudang A · last hour</small><span class="ty">⌘↵</span></div>'
           + f'<div class="pi">{ic("plus", 15)}<span>Add device…</span><span class="ty">Admin</span></div>'
           + '</div><div class="row g12 sub" style="padding:9px 14px;border-top:1px solid var(--bd2)"><span><span class="kbd">↑↓</span> move</span>'
           '<span><span class="kbd">↵</span> place in selected slot</span><span><span class="kbd">⌘↵</span> open in playback</span><span class="sp"></span><span>8 results</span></div></div>')
    frame(P, "03.7 · Non-Destructive 1x1 Maximize + Cmd+K Command Palette",
          live_frame([mx], 1, drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")), grid=1, overlay=pal, insp=False),
          "Double-click maximizes 1×1 without discarding the 8 background cameras; ⌘K jumps straight to any camera, device, site, or action across 60–200+ channels.")

    # 03.8 account menu + keyboard shortcuts
    acct_pop = pop(1136, 52, 288,
                   f'<div class="poph"><div class="av">DP</div><div class="fx"><div>Dimas Prasetyo</div><div class="sub" style="font-weight:400">IT / System owner</div></div></div>'
                   f'<div style="padding:6px">'
                   f'<div class="sub" style="padding:4px 9px 3px">Active role &amp; access</div>'
                   + "".join(f'<div class="mi{" on" if on else ""}">{ic("check" if on else "users", 14)}{r}<span class="r mono">{cap}</span></div>'
                               for r, cap, on in (("IT / System owner", "8/8 · Global", True), ("Administrator", "8/8 · Global", False),
                                                  ("Supervisor", "5/8 · Scoped", False), ("Operator", "3/8 · Scoped", False)))
                   + '<div class="hr" style="margin:5px 0"></div>'
                   + f'<div class="mi">{ic("sun", 14)}Appearance<span class="r">Dark</span></div>'
                   + f'<div class="mi">{ic("keyboard", 14)}Keyboard shortcuts<span class="r">?</span></div>'
                   + f'<div class="mi">{ic("settings-2", 14)}Settings &amp; .uvms backup</div>'
                   + f'<div class="mi">{ic("clock", 14)}Lock / switch session</div>'
                   + '<div class="hr" style="margin:5px 0"></div>'
                   + f'<div class="mi" style="color:var(--da)">{ic("log-out", 14, "da")}Sign out</div>'
                   + '</div>')
    krows = "".join(f'<div class="row g10" style="padding:8px 0;border-bottom:1px solid var(--bd2)">'
                    f'<span class="fx sm">{desc}</span><span class="kbd mono">{k}</span></div>'
                    for desc, k in (("Open quick command palette (cameras, devices, actions)", "⌘ K"),
                                    ("Switch Live wall grid layout (1×1 · 2×2 · 3×3 · 4×4)", "1  4  9  6"),
                                    ("Maximize / restore selected camera tile", "Double-click / Esc"),
                                    ("Toggle Right Camera Inspector panel", "W"),
                                    ("Toggle Left Camera & Location Drawer", "B"),
                                    ("Play / Pause active recording playback", "Space"),
                                    ("Set MP4 Export In / Out markers on timeline", "I / O"),
                                    ("Close any active popover or dialog", "Esc")))
    kb_dlg = dlg(360, 175, 580, 500, "Keyboard shortcuts",
                 f'<div class="t2 sm">Fast operator controls across 60–200+ channels. Focus inputs pause single-key shortcuts automatically.</div><div class="col">{krows}</div>',
                 f'<span class="sub">Global shortcuts active when authenticated</span><span class="sp"></span>{btn("Done", "p")}', "keyboard")
    frame(P, "03.8 · Account & Role Menu + Keyboard Shortcuts (?)",
          live_frame(free_tiles(0), drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")),
                     overlay='<div class="scrim"></div>' + kb_dlg + acct_pop, insp=False),
          "Top-right Account menu unifies role context, theme switching, Settings/.uvms backup, lock session, Sign out, and the ? Keyboard Shortcuts reference.")

    # 03.9 light parity
    frame(P, "03.9 · Live Wall 3x3 Light Theme Parity",
          live_frame(free_tiles(0), drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")), theme="light", insp=False),
          "Warm-paper Light parity flips surrounding UI chrome while keeping video surfaces #090908 dark and all status pills >= 4.5:1 WCAG contrast.", light=True)


f03()


# ═════════════════════════════ 04 · Playback & Export ═════════════════════════════════════════
def rec_badge(t="21:43:26", speed="1×"):
    return f'<span class="bdg acc">{ic("history", 11)}REC {t} · {speed}</span>'


def cal_pop(x, y):
    days = '<span>Mo</span><span>Tu</span><span>We</span><span>Th</span><span>Fr</span><span>Sa</span><span>Su</span><div></div>'
    for d in range(1, 32):
        cls = "on" if d == 17 else ("dis" if d > 17 else "")
        dot = "<i></i>" if d <= 17 and d not in (6, 7) else ""
        days += f'<div class="{cls}">{d}{dot}</div>'
    inner = (f'<div class="poph">{ic("chevron-left", 15, "mu")}<span class="fx" style="text-align:center">December 2026</span>{ic("chevron-right", 15, "mu")}</div>'
             f'<div style="padding:8px 10px 10px"><div class="cal">{days}</div>'
             f'<div class="row g6 sub" style="margin-top:8px"><span class="dot s" style="background:#5C7085"></span>Has recordings'
             f'<span class="sp"></span>6–7 Dec: NVR was off</div></div>')
    return pop(x, y, 284, inner)


def f04():
    P = "P04_playback"
    lobi = G("gedung", "Lobi Utama")
    # 04.1 single-camera playback
    t = free_tiles(0, sel_hud=False)
    t[0] = tile(lobi, "live", sel=True, show_hud=False, badges=rec_badge(), osd=False)
    pb = pb_drawer(lobi, export_side("idle"), tstates={6: "load"})
    frame(P, "04.1 · Single-Cam Playback Drawer + Calendar Popover + 8 Thumbs",
          live_frame(t, drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")), pb=pb, overlay=cal_pop(520, 262)),
          "Playback opens under the wall, never over it. The selected tile switches to REC; the other 8 stay live. Calendar dots show days with recordings.")

    # 04.2 sync playback
    four = [lobi, G("gedung", "Resepsionis"), G("gedung", "Parkir Depan"), G("parkir", "Gerbang Masuk")]
    gap = ('<div class="prob glass">' + ic("film", 20) + '<b>No recording at 21:43:26</b><span>Next recording starts 21:44:10. '
           'The other cameras keep playing.</span></div>')
    st = [tile(four[0], "live", sel=True, show_hud=False, badges=rec_badge(), osd=False),
          tile(four[1], "live", badges=rec_badge(), osd=False),
          tile(four[2], "live", badges=rec_badge(), osd=False, extra=gap),
          tile(four[3], "live", badges=rec_badge("21:43:26", "1× · +0.3 s"), osd=False)]
    sb = (f'<div class="syncbar">{ic("grid-2x2", 15)}<span>Sync playback · <b>4</b> cameras on one playhead · <b>21:43:26</b> · '
          f'drift under 0.5 s</span><span class="sp"></span><div class="sbtn">{ic("pause", 13)}Pause all</div>'
          f'<div class="sbtn live">{ic("video", 13)}Back to live</div></div>')
    pb = pb_drawer(lobi, export_side("idle"), mode="Sync · 4 cameras", sync=True)
    frame(P, "04.2 · Multi-Cam Sync Playback + Shared Transport Bar",
          live_frame(st, 2, drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")), pb=pb, top=sb, grid=2, tabs_on=3),
          "Sync is a state, not a page: mode chip reads Sync · 4. One transport drives every tile; Back to live closes playback and returns all tiles to live.")

    # 04.3 export
    t = free_tiles(0, sel_hud=False)
    t[0] = tile(lobi, "live", sel=True, show_hud=False, badges=rec_badge("21:41:02"), osd=False)
    pb = pb_drawer(lobi, export_side("progress"), head=58, hover=None, in_out=(58, 66))
    xp = f'<div class="xpill">{ic("download", 13)}Export <span class="mono">64%</span><span class="mbar"><i style="width:64%"></i></span></div>'
    toasts = ('<div class="toasts" style="right:16px;top:60px">' + toast("Clip saved · SHA-256 verified", "GerbangMasuk_20261217_2110.mp4 · 58.4 MB",
                                                                          icon="check", acts='<div class="row g6" style="margin-top:6px">' + btn("Show in folder", "s", "folder-open") + btn("Copy hash", "s g", "copy") + "</div>")
              + "</div>")
    frame(P, "04.3 · Active MP4 Export Progress + SHA-256 Completed",
          live_frame(t, drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")), pb=pb, bar_extra=xp, overlay=toasts),
          "Export uses the same playhead and I/O range. Progress lives in the top bar too, so closing the drawer never loses it. Every file gets a SHA-256.")


f04()


# ═════════════════════════════ 05 · Devices & Fleet Health ════════════════════════════════════
def page_frame(active, title, content, right_extra="", att=5, overlay="", theme="dark", unseen=0, avatar="DP", hide=()):
    return (rail(active, att, hide) + topbar(page_left(title), right_extra, att, unseen, show_grid=False, theme=theme, avatar=avatar)
            + f'<div class="page">{content}</div>' + overlay)


FLEET_COLS = "display:grid;grid-template-columns:28px 1.6fr 1.1fr 1.2fr 0.6fr 1.3fr 1.5fr 112px;gap:10px;align-items:center"


def fleet_row(d, checking=None, hl=False):
    dc, lab, tone = ST[d["st"]]
    m = MODES[d["mode"]]
    caps = "".join(f'<span class="chip{"" if c in m["caps"] else " off"}">{c}</span>' for c in ("Rec", "PTZ", "Talk", "Alarms"))
    status = (f'<span class="row g6">{ic("loader-circle", 13, "ink")}<span class="ink">Checking…</span></span>' if checking == "run" else
              f'<span class="row g6">{ic("check", 13, "ok")}<span class="ok">OK · just now</span></span>' if checking == "ok" else
              f'<span class="row g6"><span class="dot {dc} s"></span><span class="{tone if tone != "ok" else "t2"}">{lab if tone != "ok" else "Online · " + d["lat"]}</span></span>')
    act = {"ok": btn("Open", "s g"), "relay": btn("Retry direct", "s"), "offline": btn("Check", "s"), "locked": btn("17:46", "s off", "timer"),
           "nopass": btn("Add password", "s p"), "wrong": btn("Fix code", "s p")}[d["st"]]
    return (f'<div class="tr{" hl" if hl else ""}" style="{FLEET_COLS}"><div class="ck"></div><div class="col"><b class="el">{esc(d["name"])}</b>'
            f'<span class="sub el">{d["model"]} · {d["fw"]}</span></div><span class="t2 el">{m["label"]}</span><span class="mono sm t2 el">{d["addr"]}</span>'
            f'<span class="mono">{len(d["cams"])}</span><div class="row g4">{caps}</div>{status}<div class="row" style="justify-content:flex-end">{act}</div></div>')


def fleet_page(checking=None, hl=None, fade=False):
    summary = ('<div class="row g10">'
               + "".join(f'<div class="card" style="flex:1;padding:11px 14px"><div class="sub">{k}</div><div class="row g8" style="margin-top:3px">'
                         f'<span class="mono" style="font-size:20px;line-height:26px;font-weight:600">{v}</span><span class="sub">{s}</span></div></div>'
                         for k, v, s in (("Cameras", "62", "50 live · 12 dark"), ("Devices", "10", "5 OK · 5 need you"), ("Sites", "5", "Kantor Pusat has 33 cams"),
                                         ("Alarm watch", "2 / 3", "recorders · Gudang Patrol locked")))
               + "</div>")
    tools = (f'<div class="row g8">{seg(["All <em>10</em>", "Needs attention <em>5</em>", "Healthy <em>5</em>"], 0)}'
             f'<div class="srch" style="width:240px">{ic("search", 14)}Filter by name, address, serial</div><span class="sp"></span>'
             f'{btn("Check all (10)", "", "refresh-cw") if checking is None else btn("Checking 6 of 10…", "off", "loader-circle")}'
             f'{btn("Import SmartPSS XML", "", "upload")}{btn("Add device", "p", "plus")}</div>')
    head = (f'<div class="tr h" style="{FLEET_COLS}"><div class="ck"></div><span>Device</span><span>Connection</span><span>Address</span>'
            f'<span>Cams</span><span>Capabilities</span><span>Status</span><span></span></div>')
    rows = []
    for sid, sname in SITES:
        devs = [d for d in DEVICES if d["site"] == sid]
        rows.append(f'<div class="tr grp">{ic("building-2", 14, "mu")}{sname}<span class="sub" style="font-weight:400">'
                    f'{sum(len(d["cams"]) for d in devs)} cameras · {len(devs)} device{"s" if len(devs) > 1 else ""}</span></div>')
        for d in devs:
            rows.append(fleet_row(d, (checking or {}).get(d["id"]), hl == d["id"]))
    tbl = f'<div class="card tbl" style="flex:1;min-height:0;overflow:hidden">{head}{"".join(rows)}</div>'
    return summary + tools + tbl


def wiz(step, body, foot, title="Add device", h=600, w=760, x=340, y=150, sub=""):
    return dlg(x, y, w, h, title, body, foot, "server", steps(step), sub)


def brand_cards(on="Hikvision"):
    rows = [("Hikvision", "hikLocal", "Local · Hik-Connect"), ("Dahua", "dahuaLocal", "Local · P2P serial"), ("Imou", "imou", "P2P · label QR"),
            ("EZVIZ", "ezvizLocal", "Local · cloud")]
    out = "".join(f'<div class="modeb{" on" if n == on else ""}" style="height:52px;flex-direction:column;align-items:flex-start;justify-content:center;gap:0;flex:1">'
                  f'<b>{n}</b><small style="margin:0">{s}</small></div>' for n, _, s in rows)
    out += ('<div class="modeb" style="height:52px;flex-direction:column;align-items:flex-start;justify-content:center;gap:0;flex:1;opacity:.55">'
            '<b>Generic RTSP</b><small style="margin:0">Legacy catalog only</small></div>')
    return f'<div class="row g8">{out}</div>'


def f05():
    P = "P05_devices"
    # 05.1 fleet hub with batch check running
    chk = {"gedung": "ok", "parkir": "ok", "hikc": "ok", "kroya": "ok", "patrol": "run", "babakan": "run"}
    frame(P, "05.1 · Fleet & Devices Hub (10 Devices / 62 Cams + Batch Check)", page_frame("fleet", "Devices &amp; fleet health", fleet_page(chk)),
          "Grouped by site with capabilities shown as truth, not promises. Check all runs 2 at a time and skips NVR Gudang Patrol while its lockout shield is up.")

    # 05.2 wizard step 1
    lan = "".join(f'<div class="scan"><span class="dot {d} s"></span><b class="nw">{n}</b><span class="mono sm t2">{a}</span><span class="sp"></span>'
                  f'<span class="sub">{m}</span>{b}</div>'
                  for d, n, a, m, b in (("dok", "Hikvision DS-2CD2386G2", "192.168.1.71", "ISAPI · SN F9921847", btn("Use", "s")),
                                        ("dok", "Dahua DH-IPC-HFW2441S", "192.168.1.112", "CGI · SN 7H09A2", btn("Use", "s")),
                                        ("dmu", "NVR Gedung A", "192.168.1.64", "Already added", '<span class="chip">Added</span>')))
    body = (f'<div class="lbl" style="margin:0">Brand</div>{brand_cards()}'
            f'<div class="row g8"><div class="lbl" style="margin:0">How does this computer reach it?</div><span class="sp"></span></div>'
            f'<div class="row g8">{"".join(f"""<div class="modeb{' on' if i == 0 else ''}" style="flex:1">{ic(icn, 15)}{t}<small>{s}</small></div>""" for i, (icn, t, s) in enumerate((("network", "Local network", "IP or hostname"), ("cloud", "Hik-Connect", "Live only"))))}</div>'
            f'<div class="row g8"><div class="lbl" style="margin:0">Found on this network</div>{ic("loader-circle", 13, "ink")}<span class="sub">Scanning 192.168.1.0/24 · 212 of 254</span>'
            f'<span class="sp"></span><span class="btn lk">Stop</span></div><div class="col g6">{lan}</div>'
            f'<div class="note ac">{ic("upload", 15)}<div class="fx"><b>Moving from SmartPSS or iVMS?</b><br>Drop a SmartPSS device-list XML to add many Dahua recorders at once. '
            f'Each one is checked in turn and you review every result.</div>{btn("Import XML", "s")}</div>')
    foot = f'{btn("Cancel", "g")}<span class="sp"></span>{btn("Continue", "p", "arrow-right")}'
    frame(P, "05.2 · Add Device Step 1: Brand + LAN Discovery + SmartPSS XML",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + wiz(1, body, foot, h=640, y=120)),
          "Brand first, then how this computer reaches it. LAN discovery fills the address. Generic RTSP stays visible but greyed: legacy catalog only.")

    # 05.3 Imou label QR auto-fill (single focused dialog)
    qr = (f'<div class="row g16" style="align-items:flex-start"><div class="col g8" style="width:186px"><div style="width:186px;height:158px;border-radius:0;background:#0C0B0A;'
          f'border:1px solid var(--bd);position:relative;overflow:hidden">' + scene("door", 77, False)
          + '<div style="position:absolute;left:53px;top:39px;width:80px;height:80px;border:2px solid #5EC96F;border-radius:0"></div></div>'
          f'<div class="lab">{ic("qr-code", 26)}<div>SN:9K01A2BPAG00499<br>SC:L7Q2M9XK</div></div></div>'
          f'<div class="col g10 fx">{note("ok", "Label read", "Serial number and safety code filled in from the camera label photo.", "check")}'
          f'{field("Serial number", "9K01A2BPAG00499", state="fill", mono=True, hint="From label QR")}'
          f'{field("Safety code (password)", "••••••••", state="fill", mono=True, hint="From label QR · saved in OS keyring", icon="eye")}'
          f'{field("Name", "Imou Gang Depan")}</div></div>'
          f'<div class="row g6">' + "".join(f'<span class="chip{" on" if c in ("Live", "PTZ", "Talk") else " off"}">{c}</span>' for c in ALLCAPS) + '<span class="sub">Imou via P2P · no port forwarding</span></div>')
    imou_dlg = dlg(370, 175, 700, 515, "Add device · Imou P2P (scan label)", qr, f'{btn("Back", "g")}<span class="sp"></span>{btn("Connect", "p", "arrow-right")}', "qr-code", steps(2))
    frame(P, "05.3 · Add Device Step 2a: Imou Label QR Auto-Fill",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + imou_dlg),
          "Single-screen focus for Imou P2P onboarding: scanning a camera label photo fills both the serial number and the 8-char safety code at once.")

    # 05.4 SmartPSS XML batch import queue (single focused dialog)
    queue = "".join(f'<div class="scan{" off" if st == "wait" else ""}"><span class="mono sm mu" style="width:16px">{i}</span><b class="nw">{n}</b><span class="mono sm t2">{sn}</span><span class="sp"></span>{r}</div>'
                    for i, n, sn, st, r in ((1, "CS KROYA", "7C0031EPAZ00112", "ok", pill("Direct · 8 cams", "ok")),
                                            (2, "CS BABAKAN", "7C0031EPAZ00286", "run", f'<span class="row g6 ink sm">{ic("loader-circle", 13)}Asking P2P server…</span>'),
                                            (3, "CS PATROL", "8E0194KPAZ00901", "wait", '<span class="chip">Already added · skipped</span>'),
                                            (4, "CS PERUM", "8E0194KPAZ00377", "wait", '<span class="sub">Waiting</span>'),
                                            (5, "CS SAMPANG", "8E0194KPAZ00412", "wait", '<span class="sub">Waiting</span>'),
                                            (6, "CS MAOS", "8E0194KPAZ00455", "wait", '<span class="sub">Waiting</span>')))
    p2p = (f'<div class="row g8"><span class="b">SmartPSS XML · 6 Dahua devices queued</span><span class="sp"></span><span class="sub">Device 2 of 6</span></div>'
           f'<div class="pbar" style="margin:0"><i style="width:33%"></i></div><div class="col g6">{queue}</div>'
           f'{note("ac", "P2P works without port forwarding", "Direct UDP when allowed; otherwise falls back to Dahua relay (slower, SD only). Unadded devices are stepped through sequentially.")}')
    batch_dlg = dlg(380, 165, 680, 535, "Dahua P2P · SmartPSS batch queue", p2p, f'{btn("Back", "g")}{btn("Pause", "s", "pause")}<span class="sp"></span>{btn("Skip this one", "")}{btn("Review 1 ready", "p")}', "network", steps(2))
    frame(P, "05.4 · Add Device Step 2b: SmartPSS XML Batch Queue (Dahua P2P)",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + batch_dlg),
          "Importing a SmartPSS XML file skips already-added devices and steps sequentially through each Dahua serial with Pause and Skip controls.")

    # 05.5 Hikvision Lockout Shield (single focused dialog)
    shield = (f'{note("da", "5 wrong passwords on 10.20.4.15 — device locked this computer", "Retrying now would restart Hikvision\'s 30-minute timer across every app on this PC, so checks and playback pause automatically.", "shield-alert")}'
              f'<div class="col g8" style="align-items:center;text-align:center;padding:12px 0 8px;background:var(--bg);border:1px solid var(--bd2)">'
              f'<div class="fk" style="color:var(--da)">COOLDOWN REMAINING · COUNTED BY DEVICE</div>'
              f'<div class="mono" style="font-size:38px;line-height:44px;font-weight:600;color:var(--tx)">17:46</div>'
              f'<div class="sub">Auto-unblocks at ~22:32 · zero credentials sent until timer reaches 00:00</div></div>'
              f'{field("Queue corrected password (tried once at 22:32)", "••••••••••••", state="foc", icon="eye", hint="Does not fire before cooldown expires")}'
              f'<div class="col g6"><div class="sub">All 5 surfaces sharing this Lockout Shield for 10.20.4.15:</div>'
              f'<div class="row g6 wrap">' + "".join(f'<span class="chip on">{x}</span>' for x in ("Wizard", "Edit connection", "Attention drawer", "Check all", "Playback")) + '</div></div>')
    shield_dlg = dlg(380, 145, 680, 575, "Lockout shield active · NVR Gudang Patrol", shield, f'{btn("Back", "g")}{btn("Close", "g")}<span class="sp"></span>{btn("Save and try at 22:32", "p", "timer")}', "shield-alert",
                     sub="Hikvision Local · 10.20.4.15")
    frame(P, "05.5 · Add Device Step 2c: Hikvision Lockout Shield (17:46 Cooldown)",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + shield_dlg),
          "One shared shield keyed by address/serial stops all retries during a device lockout and lets the admin queue the corrected password for auto-retry.")

    # 05.6 review + capability preview + site picker
    chans = "".join(f'<div class="row g8" style="height:30px;border-bottom:1px solid var(--bd2)"><div class="ck{" on" if i != 6 else ""}">{ic("check", 11, sw=3) if i != 6 else ""}</div>'
                    f'<span class="mono mu sm" style="width:26px">CH{i}</span><span class="fx el">{n}</span><span class="mono sm mu">{"704×576 · H.264" if i % 3 else "1920×1080 · H.265"}</span></div>'
                    for i, n in enumerate(["Gerbang Masuk", "Pos Satpam", "Loading Dock", "Gerbang Keluar", "Parkir Motor", "(no signal)", "Parkir Mobil B", "Jalur Truk"], 1))
    review = (f'<div class="row g16" style="align-items:flex-start"><div class="col g10" style="width:300px"><div class="kvg">'
              + "".join(f'<span class="k">{k}</span><span class="{c}">{v}</span>' for k, v, c in
                        (("Device", "DHI-NVR4216-4KS2", ""), ("Firmware", "V4.002.10", "mono"), ("Serial", "6J0A1B7PAZ4D2E1", "mono"), ("Connection", "Dahua Local · 192.168.1.108", ""),
                         ("Clock", "−0.3 s vs this computer", "")))
              + '</div><div class="lbl" style="margin:4px 0 0">What works with this device</div><div class="row g6 wrap">'
              + "".join(f'<span class="chip on">{c}</span>' for c in ALLCAPS) + '</div>'
              f'{field("Site", "Kantor Pusat", icon="chevron-down", state="foc")}</div>'
              f'<div class="col fx"><div class="row g8" style="margin-bottom:6px"><b>Cameras</b><span class="sub">7 of 8 selected · 12 more channels empty</span></div>{chans}</div></div>')
    site_pop = pop(376, 572, 300, '<div style="padding:5px">' + "".join(
        f'<div class="mi{" on" if n == "Kantor Pusat" else ""}">{ic("building-2", 14)}{n}<span class="r">{c}</span></div>' for n, c in
        (("Kantor Pusat", "33 cams"), ("Cabang Kroya", "8"), ("Cabang Patrol", "12"), ("Gudang Tuparev", "3"))) +
        f'<div class="hr" style="margin:4px 0"></div><div class="mi">{ic("plus", 14)}New site…</div></div>')
    rv = wiz(3, review, f'{btn("Back", "g")}<span class="sp"></span><span class="sub">Password saved in the OS keyring</span>{btn("Add 7 cameras", "p", "check")}',
             title="Review · NVR Parkir Timur", h=560, w=820, x=310, y=150)
    frame(P, "05.6 · Add Device Step 3: Review + Capability Preview + Site Picker",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + rv + site_pop),
          "Step 3 shows real detected model, firmware, clock offset, supported features, active channels, and site assignment before saving.")

    # 05.7 edit device connection + maintenance tools (single focused dialog)
    ed = (f'{field("Address", "10.20.4.15", mono=True)}<div class="frm">{field("HTTP port", "80", mono=True)}{field("RTSP port", "554", mono=True)}'
          f'{field("Username", "admin")}{field("Password", "Leave blank to keep saved", icon="eye")}</div>'
          f'<div class="row g12">{tog("Use HTTPS", True)}<span class="sub wa">2-way Talk is unavailable over HTTPS on this model</span></div>'
          f'<div class="hr"></div><div class="lbl" style="margin:0">Device maintenance tools</div><div class="row g8">{btn("Sync clock", "s", "clock")}{btn("Restart device", "s", "power")}'
          f'{btn("Reboot camera CH3", "s", "refresh-cw")}</div>')
    e1 = dlg(400, 195, 640, 460, "Edit connection · NVR Gudang Patrol", ed, f'{btn("Remove device", "dt", "trash-2")}<span class="sp"></span>{btn("Cancel", "g")}{btn("Save", "p")}', "pencil")
    frame(P, "05.7 · Edit Device Connection & Maintenance Tools",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + e1),
          "Connection editor keeps saved passwords when blank, warns immediately when HTTPS disables 2-way Talk, and groups clock sync / restart tools.")

    # 05.8 edit camera RTSP override & visibility (single focused dialog)
    cm = (f'{field("Camera display name", "Gudang A")}'
          f'{field("RTSP main stream path (optional override)", "/Streaming/Channels/601", mono=True, err="RTSP refused this path (404). Leave blank to use the default device path.")}'
          f'{field("RTSP sub stream path (optional override)", "", ph="/Streaming/Channels/602", mono=True, hint="Credentials are never permitted inside RTSP paths")}'
          f'<div class="row g16" style="margin-top:4px">{tog("Show in camera drawer", True)}{tog("PTZ control enabled", False)}</div>')
    e2 = dlg(395, 225, 650, 410, "Camera · Gudang A", cm, f'<span class="sp"></span>{btn("Cancel", "g")}{btn("Save", "p")}', "video", sub="NVR Gedung A · Channel 6")
    frame(P, "05.8 · Edit Camera RTSP Override & Visibility",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + e2),
          "Per-camera settings accessible from both Fleet and Locations: validates RTSP overrides cleanly and never allows embedded usernames or tokens.")


f05()


# ═════════════════════════════ 06 · Events & Alarms ═══════════════════════════════════════════
KIND_TONE = {"Line crossing": "da", "Intrusion": "da", "Motion": "wa", "Video loss": "wa", "Tamper": "da", "Disk full": "wa"}
ALARMS = [("22:13:52", "parkir", "Gerbang Masuk", "Line crossing", True), ("22:13:20", "gedung", "Pintu Belakang", "Intrusion", True),
          ("22:11:05", "parkir", "Loading Dock", "Motion", False), ("22:06:41", "gedung", "Parkir Depan", "Motion", False),
          ("22:02:17", "parkir", "Pagar Timur", "Line crossing", False), ("21:58:30", "gedung", "Ruang Genset", "Video loss", False),
          ("21:51:12", "gedung", "Halaman Samping", "Motion", False), ("21:46:12", "gedung", "Lobi Utama", "Line crossing", False),
          ("21:40:03", "parkir", "Area Bongkar", "Motion", False), ("21:33:48", "parkir", "Jalur Truk", "Tamper", False)]


def mini_scene(dev, name, w=72, h=44, seed_off=0):
    c = G(dev, name)
    return f'<div style="width:{w}px;height:{h}px;border-radius:0;overflow:hidden;position:relative;flex:none;background:#11100F">{scene(c["sc"], c["seed"] + seed_off, c["ir"])}</div>'


def alarm_row(t, dev, name, kind, new, compact=False):
    tone = KIND_TONE[kind]
    n = '<span class="dot dda s"></span>' if new else '<span class="dot s" style="background:transparent"></span>'
    acts = f'<div class="ib">{ic("history", 15)}</div><div class="ib">{ic("video", 15)}</div>'
    return (f'<div class="row g10" style="padding:7px 10px;border-bottom:1px solid var(--bd2)">{n}{mini_scene(dev, name, 64, 40)}'
            f'<div class="fx col"><div class="row g6"><b class="el">{name}</b>{pill(kind, tone)}</div><span class="sub el">{DEV[dev]["name"]} · '
            f'<span class="mono">{t}</span></span></div>{acts}</div>')


def f06():
    P = "P06_events"
    # 06.1 alarm popover + toast queue over the wall
    t = free_tiles(-1)
    t[3] = tile(G("parkir", "Gerbang Masuk"), "live", ring="red", badges=f'<span class="bdg red">{ic("bell", 11)}Line crossing · 22:13:52</span>')
    head = (f'<div class="poph">{ic("bell", 15)}<span>Live alarms</span><span class="sub" style="font-weight:400">watching 2 of 3 recorders</span>'
            f'<span class="sp"></span>{btn("Pause", "s g", "bell-off")}</div>')
    lst = "".join(alarm_row(*a) for a in ALARMS[:5])
    ftr = (f'<div class="row g8" style="padding:8px 10px">{note("da", "NVR Gudang Patrol is not watched", "It blocked this computer. Watching resumes at 22:32.", "lock")}</div>'
           f'<div class="row" style="padding:0 10px 10px">{btn("Mark all seen", "s g", "check")}<span class="sp"></span>{btn("Open Events", "s", "arrow-right")}</div>')
    p = pop(986, 52, 440, head + lst + ftr)
    toasts = ('<div class="toasts" style="right:16px;bottom:16px">'
              + toast("Intrusion · Pintu Belakang", "NVR Gedung A · 22:13:20", True, acts='<div class="row g6" style="margin-top:6px">' + btn("Play 10 s before", "s", "history") + btn("Show live", "s g", "video") + "</div>")
              + toast("Line crossing · Gerbang Masuk", "NVR Parkir Timur · 22:13:52 · tile flashed", True)
              + '<div class="toast" style="padding:6px 12px"><span class="sub">+1 more · toasts stack up to 3, the rest wait in Live alarms</span></div></div>')
    frame(P, "06.1 · Global Alarm Drawer & Stacked Toast Queue over Live Wall",
          live_frame(t, drawer_html=drawer(0, default_drawer_body(FREE_SLOTS)), unseen=3, overlay=p + toasts),
          "The Alarms pill counts unseen alarms and watched recorders. Toasts stack to 3; the matching tile flashes red. Play 10 s before opens playback, not a new page.")

    # 06.2 live alarm watch page
    tabs = f'<div class="row g12">{seg(["Live <em>2/3 recorders</em>", "Recorded"], 0)}<span class="sp"></span>{tog("Toasts", True)}{tog("Sound", False)}{btn("Pause watching", "", "bell-off")}</div>'
    notices = (f'<div class="row g10">{note("da", "NVR Gudang Patrol · not watched", "Blocked this computer after wrong passwords. Watching resumes on its own at 22:32; retried every 60 s after that.", "lock")}'
               f'{note("", "Only local Hikvision and Dahua recorders send alarms", "CS KROYA, CS PATROL and CS BABAKAN (Dahua P2P), Imou and EZVIZ: use motion marks in Playback.", "info")}</div>')
    kinds = '<div class="row g6">' + "".join(f'<span class="kp on"><i style="background:{"#FF7A70" if KIND_TONE[k] == "da" else "#EDAA3B"}"></i>{k}</span>' for k in KIND_TONE) + "</div>"
    lst = "".join(alarm_row(*a) for a in ALARMS)
    side = (f'<div class="card" style="width:340px;flex:none;display:flex;flex-direction:column"><div class="ch"><h2>Watched recorders</h2></div>'
            + "".join(f'<div class="row g10" style="padding:10px 12px;border-bottom:1px solid var(--bd2)"><span class="dot {d} s"></span><div class="fx"><b>{n}</b><div class="sub">{s}</div></div>{r}</div>'
                      for d, n, s, r in (("dok", "NVR Gedung A", "Hikvision Local · ISAPI alert stream", pill("Watching", "ok")),
                                         ("dok", "NVR Parkir Timur", "Dahua Local · eventManager attach", pill("Watching", "ok")),
                                         ("dda", "NVR Gudang Patrol", "Hikvision Local · blocked, 17:46", pill("Paused", "da"))))
            + '<div class="ch" style="border-top:1px solid var(--bd2)"><h2>Down devices</h2></div>'
            + "".join(f'<div class="row g10" style="padding:8px 12px"><span class="dot dda s"></span><span class="fx">{n}</span><span class="sub">{s}</span></div>'
                      for n, s in (("CS BABAKAN", "offline since 21:02"), ("Imou Gang Depan", "no password"), ("EZVIZ Pintu Gudang", "wrong code")))
            + "</div>")
    content = (tabs + notices + f'<div class="row g12" style="flex:1;min-height:0;align-items:stretch"><div class="card fx" style="display:flex;flex-direction:column;overflow:hidden">'
               f'<div class="ch"><h2>Today</h2><span class="sub">10 alarms · 2 unseen</span><span class="sp"></span>{kinds}</div>{lst}</div>{side}</div>')
    frame(P, "06.2 · Live Alarms Watch + Down-Device Notices", page_frame("events", "Events &amp; alarms", content, unseen=2),
          "Watching 2 of 3 is the honest number. Each unwatched recorder says why and when it comes back. Unsupported modes are named, not silently empty.")

    # 06.3 recorded events search
    filt = (f'<div class="row g8"><div class="inp" style="width:330px">{ic("video", 14, "mu")}<span class="chip on">Gerbang Masuk</span><span class="chip on">Loading Dock</span>'
            f'<span class="chip on">+2</span><span class="sp"></span>{ic("chevron-down", 13, "mu")}</div>'
            + "".join(f'<span class="chip{" on" if k in ("Line crossing", "Intrusion", "Motion") else ""}">{k}</span>' for k in KIND_TONE)
            + f'<span class="sp"></span><div class="btn">{ic("calendar", 14)}Today 18:00 – 22:14{ic("chevron-down", 12)}</div></div>')
    prog = (f'<div class="prog row g10">{ic("loader-circle", 15, "ink")}<span class="fx">Searching as you filter · NVR Parkir Timur · 3 of 4 cameras · 38 found so far'
            f'<div class="pbar"><i style="width:72%"></i></div></span>{btn("Cancel", "s")}</div>')
    cards = []
    evs = [("22:11:05", "parkir", "Loading Dock", "Motion"), ("22:02:17", "parkir", "Pagar Timur", "Line crossing"), ("21:52:40", "parkir", "Gerbang Masuk", "Line crossing"),
           ("21:47:09", "parkir", "Loading Dock", "Motion"), ("21:40:03", "parkir", "Area Bongkar", "Motion"), ("21:31:22", "parkir", "Gerbang Masuk", "Intrusion"),
           ("21:12:56", "parkir", "Loading Dock", "Motion"), ("20:58:11", "parkir", "Gerbang Masuk", "Line crossing"), ("20:44:37", "parkir", "Area Bongkar", "Motion"),
           ("20:31:08", "parkir", "Loading Dock", "Motion"), ("20:17:45", "parkir", "Gerbang Masuk", "Motion"), ("20:02:30", "parkir", "Pagar Timur", "Intrusion"),
           ("19:48:16", "parkir", "Loading Dock", "Motion"), ("19:36:02", "parkir", "Area Bongkar", "Line crossing"), ("19:21:44", "parkir", "Gerbang Masuk", "Motion"),
           ("19:07:31", "parkir", "Pagar Timur", "Motion"), ("18:52:18", "parkir", "Loading Dock", "Intrusion"), ("18:40:05", "parkir", "Gerbang Masuk", "Line crossing")]
    for i, (tt, dv, n, k) in enumerate(evs):
        cards.append(f'<div class="card" style="overflow:hidden{";outline:2px solid var(--ac)" if i == 2 else ""}"><div style="height:118px;position:relative;background:#11100F">'
                     f'{scene(G(dv, n)["sc"], G(dv, n)["seed"] + i, G(dv, n)["ir"])}<span class="bdg" style="position:absolute;left:6px;bottom:6px">{tt}</span></div>'
                     f'<div style="padding:8px 10px" class="col g4"><div class="row g6"><b class="el fx">{n}</b>{pill(k, KIND_TONE[k])}</div>'
                     f'<span class="sub">NVR Parkir Timur · 0:{12 + i * 3 % 40:02d} clip</span></div></div>')
    grid = f'<div style="display:grid;grid-template-columns:repeat(6,1fr);gap:10px">{"".join(cards)}</div>'
    tabs2 = f'<div class="row g12">{seg(["Live <em>2/3 recorders</em>", "Recorded"], 1)}<span class="sp"></span><span class="sub">Results open in Playback at the event, 10 s before</span></div>'
    frame(P, "06.3 · Recorded Events Auto-Search + Camera/Kind Filters + Cancel",
          page_frame("events", "Events &amp; alarms", tabs2 + filt + prog + grid),
          "No Search button: changing a filter searches again and the old search is cancelled. Progress names the recorder and can be stopped.")


f06()


# ═════════════════════════════ 07 · Admin & System ════════════════════════════════════════════
ACTIONS = ["View live", "Recordings", "Snapshot", "Export", "PTZ", "Manage devices", "Manage users", "View audit"]
ROLE_CAP = {"Operator": 3, "Supervisor": 5, "Administrator": 8, "IT / System owner": 8}
USERS = [("DP", "Dimas Prasetyo", "IT / System owner", "All sites", "Active now"), ("SW", "Sari Wulandari", "Administrator", "All sites", "2 h ago"),
         ("BS", "Budi Santoso", "Supervisor", "Kantor Pusat, Cabang Patrol", "Yesterday"), ("AN", "Andi Nugroho", "Supervisor", "Cabang Babakan", "3 days ago"),
         ("RK", "Rina Kurniawati", "Operator", "Kantor Pusat, Cabang Kroya", "Active now"), ("AG", "Agus Gunawan", "Operator", "Gudang Tuparev · 1 camera", "Disabled")]


def settings_page():
    def scard(icon_n, title, sub, body):
        return (f'<div class="card col"><div class="ch">{ic(icon_n, 16, "ink")}<div class="fx"><h2>{title}</h2>'
                f'<div class="sub">{sub}</div></div></div><div class="col g10" style="padding:14px">{body}</div></div>')

    c_uvms = scard("hard-drive", "Setup file (.uvms)", "Encrypted AES-256-GCM migration between computers",
                   f'<div class="row g10" style="padding:8px 0;border-bottom:1px solid var(--bd2)"><div class="fx"><b>Export setup file</b>'
                   f'<div class="sub">Sites, devices, layouts + optional System-owner encrypted passwords</div></div>{btn("Export…", "s", "upload")}</div>'
                   f'<div class="row g10" style="padding:8px 0"><div class="fx"><b>Import setup file</b>'
                   f'<div class="sub">Dry-run collision preview + 64-host connection check</div></div>{btn("Import…", "s", "download")}</div>')

    c_upd = scard("download", "Software update", "Unified VMS 0.2.0 · signed releases checked daily",
                  f'{note("", "Version 0.2.1 available (61 MB)", "Fixes Imou Talk timeout, faster Dahua P2P relay, and timeline DST spacing. Restarts wait until MP4 exports finish.", "download")}'
                  f'<div class="row g8">{btn("Review and install…", "s p", "download")}{btn("Check now", "s g", "refresh-cw")}</div>')

    c_key = scard("key-round", "Device passwords & keyring", "Stored locally inside macOS Keychain",
                  f'{note("ok", "10 device credentials sealed in OS Keychain", "Passwords stay off disk and never leave this workstation unless exported by a System owner.", "shield-check")}')

    c_app = scard("sun", "Appearance & session", "Video wall #090908 always stays dark in both themes",
                  f'<div class="row g12"><b>Interface theme</b><span class="sp"></span>{seg(["Dark · Carbon", "Light · Paper"], 0)}</div>'
                  f'<div class="row g12" style="padding-top:6px;border-top:1px solid var(--bd2)"><div class="fx"><b>12-hour operator session</b>'
                  f'<div class="sub">Signed in as Dimas Prasetyo (IT / System owner)</div></div>{btn("Sign out", "s", "log-out")}</div>')

    c_caps = scard("sliders-horizontal", "Supported connection modes", "7 vendor integrations + read-only legacy RTSP catalog",
                   f'<div class="row g6 wrap">' + "".join(f'<span class="chip on">{x}</span>' for x in ("Hikvision Local", "Hik-Connect Team", "Dahua Local", "Dahua P2P", "EZVIZ Local", "EZVIZ Cloud", "Imou P2P")) + '<span class="chip off">Generic RTSP (legacy)</span></div>')

    return (f'<div style="display:grid;grid-template-columns:repeat(2,minmax(0,1fr));gap:14px;max-width:1180px">'
            f'{c_uvms}{c_upd}{c_key}{c_app}<div style="grid-column:1/3">{c_caps}</div></div>')


def f07():
    P = "P07_admin"
    # 07.1 users + matrix (de-bloated Master-Detail Workspace)
    roster = [
        ("DP", "Dimas Prasetyo", "Owner", "ac", "dimas.p · All 5 sites · You", False),
        ("SW", "Sari Wulandari", "Admin", "", "sari.w · All 5 sites · 2h ago", False),
        ("BS", "Budi Santoso", "Supervisor", "", "budi.s · 2 sites + 3 cams", False),
        ("AN", "Andi Nugroho", "Supervisor", "", "andi.n · 1 site · 3d ago", False),
        ("RK", "Rina Kurniawati", "Operator", "", "rina.k · 2 of 5 sites · Active now", True),
        ("AG", "Agus Gunawan", "Disabled", "", "agus.g · Operator · 1 cam", False),
    ]
    urows = "".join(
        f'<div class="row g10" style="padding:11px {"12px 11px 10px" if sel else "12px"};border-bottom:1px solid var(--bd2);'
        f'{"background:var(--sel);border-left:2px solid var(--ac);" if sel else ""}'
        f'{"opacity:.55;" if b == "Disabled" else ""}">'
        f'<div class="av" style="width:30px;height:30px">{a}</div>'
        f'<div class="col g2 fx"><b class="el">{n}</b><span class="sub el">{sc}</span></div>'
        f'{pill(b, bk)}</div>'
        for a, n, b, bk, sc, sel in roster
    )
    users = (
        f'<div class="card col" style="width:312px;flex:none">'
        f'<div class="ch"><h2>Users</h2><span class="sub mono">6 · 1 disabled</span><span class="sp"></span>'
        f'{btn("New user", "s p", "plus")}</div>'
        f'<div style="padding:8px 10px;border-bottom:1px solid var(--bd2)">'
        f'<div class="inp" style="height:28px">{ic("search", 13, "mu")}<span class="ph">Filter users or roles…</span></div></div>'
        f'<div class="col">{urows}</div>'
        f'<div style="padding:9px 12px;border-top:1px solid var(--bd2)">'
        f'<span class="sub">5 active · 1 disabled · Argon2id local auth</span></div></div>'
    )

    scoped_cols = [("Live", 108, False), ("Recordings", 112, False), ("Snapshot", 108, False), ("Export", 122, True), ("PTZ", 122, True)]
    head = (
        '<div class="mxr h" style="height:34px"><div style="flex:1;padding:0 14px">Site</div>'
        + "".join(
            f'<div style="width:{w}px;height:100%;padding:0;display:flex;align-items:center;justify-content:center;gap:4px;'
            f'{"background:var(--bg);color:var(--mu)" if lk else ""}">{ic("lock", 11) if lk else ""}{c}</div>'
            for c, w, lk in scoped_cols
        )
        + "</div>"
    )
    site_grants = [
        ("pusat", [1, 1, 1], "1 cam override"),
        ("kroya", [1, 1, 0], ""),
        ("patrol", [0, 0, 0], ""),
        ("tuparev", [0, 0, 0], ""),
        ("babakan", [0, 0, 0], ""),
    ]

    def mrow(sid, on, extra=""):
        devs = [d for d in DEVICES if d["site"] == sid]
        cam_cnt = sum(len(d["cams"]) for d in devs)
        dev_cnt = len(devs)
        has_any = any(on)
        meta = f'{cam_cnt} cam{"s" if cam_cnt != 1 else ""} · {dev_cnt} device{"s" if dev_cnt != 1 else ""}'
        badge = f'<span class="chip">{extra}</span>' if extra else ""
        left = (
            f'<div style="flex:1;min-width:0;padding:0 14px;display:flex;align-items:center;justify-content:space-between;gap:8px">'
            f'<span style="display:flex;flex-direction:column;gap:1px;min-width:0">'
            f'<b class="el{"" if has_any else " mu"}">{SITE[sid]}</b>'
            f'<span class="sub mono">{meta}</span></span>{badge}</div>'
        )
        cells = ""
        for i, (_, w, lk) in enumerate(scoped_cols):
            if lk:
                cells += f'<div style="width:{w}px;height:100%;padding:0;display:flex;align-items:center;justify-content:center;background:var(--bg);color:var(--mu)"><span class="mono sm">–</span></div>'
            else:
                v = on[i]
                cells += (
                    f'<div style="width:{w}px;height:100%;padding:0;display:flex;align-items:center;justify-content:center">'
                    f'<div class="ck{" on" if v else ""}" style="padding:0">{ic("check", 11, sw=3) if v else ""}</div></div>'
                )
        return f'<div class="mxr" style="height:48px">{left}{cells}</div>'

    mx = f'<div class="mx">{head}' + "".join(mrow(sid, on, ex) for sid, on, ex in site_grants) + "</div>"
    role_strip = (
        f'<div class="row g12" style="padding:11px 16px;border-bottom:1px solid var(--bd2);background:var(--bg)">'
        f'<span class="mono xs mu" style="letter-spacing:.06em;text-transform:uppercase">Role</span>'
        f'<div class="inp" style="width:184px;height:30px"><span class="fx b">Operator</span>{ic("chevron-down", 14, "mu")}</div>'
        f'<div style="width:1px;height:20px;background:var(--bd2)"></div>'
        f'<span class="mono xs mu" style="letter-spacing:.06em;text-transform:uppercase">Ceiling</span>'
        f'<div class="row g6 fx" style="min-width:0">'
        f'<span class="chip" style="border-color:rgba(94,201,111,.42);color:var(--ok);gap:4px">{ic("check", 11, sw=2.5)}Live · Recordings · Snapshot</span>'
        f'<span class="chip" style="color:var(--mu);gap:4px">{ic("lock", 11)}Export &amp; PTZ · Supervisor+</span>'
        f'<span class="chip" style="color:var(--mu);gap:4px">{ic("lock", 11)}Devices, Users &amp; Audit · Admin+</span>'
        f'</div></div>'
    )
    cam_override_bar = (
        f'<div class="row g8" style="background:var(--bg);border:1px solid var(--bd2);padding:8px 12px">'
        f'{ic("video", 13, "mu")}<b class="sm">Camera exception (1):</b>'
        f'<span class="sm t2">Resepsionis (NVR Gedung A · Kantor Pusat)</span>'
        f'<span class="chip">Recordings only</span>'
        f'<span class="sp"></span><span class="sub">Overrides site Live grant by immutable camera ID</span></div>'
    )
    detail = (
        f'<div class="card fx col" style="min-width:0">'
        f'<div class="ch" style="padding:12px 16px;gap:12px">'
        f'<div class="av" style="width:32px;height:32px;font-size:12px">RK</div>'
        f'<div class="fx col g2"><div class="row g8"><h2>Rina Kurniawati</h2><span class="mono sm mu">rina.k</span>{pill("Active", "ok", True)}</div>'
        f'<div class="sub">Active now · 2 of 5 sites (41 cameras · 1 camera override)</div></div>'
        f'{tog("Account active", True)}<span style="width:2px"></span>{btn("Reset password", "s", "key-round")}</div>'
        f'{role_strip}'
        f'<div class="col g10" style="padding:16px">'
        f'<div class="row"><span class="b">Per-site camera access</span><span class="sub" style="margin-left:8px">2 of 5 sites granted</span><span class="sp"></span>'
        f'<span class="sub">Snapshot is independent of MP4 Export · locked columns exceed Operator ceiling</span></div>'
        f'{mx}{cam_override_bar}</div>'
        f'<div style="padding:10px 16px;border-top:1px solid var(--bd2)">'
        f'<div class="row g8">{ic("shield-check", 14, "mu")}'
        f'<span class="sub">Only an IT / System owner can create, edit, reset, or demote System owner accounts. Administrators and System owners hold global access across all sites.</span>'
        f'</div></div></div>'
    )
    frame(P, "07.1 · Users & Per-Site RBAC Matrix (Snapshot + Role Caps)",
          page_frame("users", "Users &amp; permissions", f'<div class="row g16" style="align-items:flex-start">{users}{detail}</div>'),
          "Slim user roster + single 5-column per-site matrix (Live, Recordings, Snapshot, Export, PTZ) with inline role ceiling chips and locked columns above the role cap.")

    # 07.2 audit
    acols = "display:grid;grid-template-columns:150px 150px 1.6fr 1fr 118px;gap:10px;align-items:center"
    evs = [("22:14:02", "Dimas Prasetyo", "Verified audit chain", "1,284 entries", "9f2c41e0"), ("22:13:52", "System", "Alarm · line crossing", "Gerbang Masuk", "c7b01a93"),
           ("22:12:30", "Dimas Prasetyo", "Exported clip", "Lobi Utama 21:39:40 · 5 min", "41de8b72"), ("22:08:19", "Sari Wulandari", "Changed password", "NVR Gudang Patrol", "0b6e3fa4"),
           ("22:08:11", "System", "Device blocked this computer", "10.20.4.15 · 30 min", "e2a9cd15"), ("21:58:44", "Sari Wulandari", "Wrong password ×5", "NVR Gudang Patrol", "5f13b8c0"),
           ("21:42:06", "Rina Kurniawati", "Took snapshot", "CAM 3 · CS KROYA", "a8d4e617"), ("21:30:00", "Dimas Prasetyo", "Changed role", "Budi Santoso → Supervisor", "3c97f2d8"),
           ("21:02:10", "System", "Device offline", "CS BABAKAN", "7e40a1b9"), ("20:47:33", "Budi Santoso", "Moved PTZ", "Parkir Depan · preset Gerbang", "d15c6e04"),
           ("20:15:09", "Dimas Prasetyo", "Signed in", "MacBook-IT · 10.0.4.22", "b2f8094a"), ("19:58:51", "Sari Wulandari", "Added device", "Imou Gang Depan", "6a0e7d33")]
    rows = "".join(f'<div class="tr{" hl" if i == 3 else ""}" style="{acols};min-height:36px"><span class="mono t2">17 Dec {t}</span><span class="el">{who}</span><b class="m el">{w}</b>'
                   f'<span class="t2 el">{tgt}</span><span class="mono sm mu">{h}…</span></div>' for i, (t, who, w, tgt, h) in enumerate(evs))
    tbl = (f'<div class="card tbl fx" style="min-width:0;overflow:hidden"><div class="tr h" style="{acols}"><span>When</span><span>Who</span><span>What</span><span>Target</span><span>Hash</span></div>{rows}</div>')
    det = (f'<div class="card" style="width:380px;flex:none;display:flex;flex-direction:column"><div class="ch"><h2>Changed password</h2><span class="sp"></span>{pill("In chain", "ok", True)}</div>'
           f'<div class="col g10" style="padding:12px 14px"><div class="kvg">' + "".join(f'<span class="k">{k}</span><span class="{c}">{v}</span>' for k, v, c in
           (("When", "17 Dec 2026 22:08:19 WIB", "mono"), ("Who", "Sari Wulandari · Administrator", ""), ("From", "MacBook-Ops · 10.0.4.31", ""), ("Device", "NVR Gudang Patrol", ""),
            ("Entry", "#1,279", "mono"))) + '</div>'
           f'<div class="lbl" style="margin:0">Previous hash</div><div class="hash">5f13b8c0 2a7e9d41 c3b0f866 9e12d7a5<br>04bc71e3 aa58f2d9 6e30c147 b98d2f10</div>'
           f'<div class="lbl" style="margin:0">This entry</div><div class="hash">0b6e3fa4 71c2d8e9 a5f04b17 3de8c962<br>f1a7b30e 58c9d24f 0e6b1a73 c2d95e48</div>'
           f'<div class="sub">The new password itself is never logged. Each hash covers the entry and the one before it, so a changed or deleted row breaks the chain.</div></div></div>')
    top = (f'<div class="row g10">{note("ok", "Chain verified · 1,284 entries · SHA-256", "Checked 22:14:02 in 0.8 s. Nothing was changed or removed since the first entry (3 Nov 2026).", "shield-check")}'
           f'<div class="col g6">{btn("Verify again", "", "refresh-cw")}{btn("Export CSV", "", "file-spreadsheet")}</div></div>'
           f'<div class="row g8">{seg(["All", "Sign-ins", "Devices", "Video", "Users", "Alarms"], 0)}<div class="srch" style="width:260px">{ic("search", 14)}Filter by person, device, action</div>'
           f'<span class="sp"></span><div class="btn">{ic("calendar", 14)}Today{ic("chevron-down", 12)}</div></div>')
    frame(P, "07.2 · Audit Log + SHA-256 Chain Verified + Detail + CSV",
          page_frame("audit", "Audit trail", top + f'<div class="row g12" style="flex:1;min-height:0;align-items:stretch">{tbl}{det}</div>'),
          "Every entry chains the previous hash. Verify recomputes the chain and names the first broken row if any. CSV export is logged too.")

    # 07.3 clean unobstructed Settings page
    frame(P, "07.3 · System Settings — Setup File, Updates, Keyring & Appearance",
          page_frame("settings", "System settings", settings_page()),
          "Clean unobstructed System hub reached from the left-rail Settings gear or top-right Account menu: .uvms backup, signed updates, OS keyring, and theme parity.")

    # 07.4 Export setup file (.uvms) (single focused dialog)
    exb = (f'<div class="col g10">{check("Devices and cameras", True, "10 devices · 62 cameras")}{check("Sites, locations and saved layouts", True, "5 sites · 3 locations · 1 layout")}'
           f'{check("Users and roles", True, "System owner only · 6 users")}{check("Saved device passwords", True, "System owner only · encrypted with the passphrase below")}</div>'
           f'<div class="lbl" style="margin:0">Passphrase · write it down, it is not stored</div><div class="row g8"><div class="inp fx" style="height:44px">'
           f'<span class="mono" style="font-size:16px;letter-spacing:.06em">7K2QX-M9D4P-RT3VW-ZB8NC-4HJ6F</span></div>{btn("Copy", "", "copy")}</div>'
           f'<div class="sub">25 characters, Crockford Base32 (no I, L, O or U). Anyone with the file and this passphrase gets every saved password.</div>')
    ex = dlg(410, 170, 620, 520, "Export setup file (.uvms)", exb, f'{btn("Cancel", "g")}<span class="sp"></span>{btn("Save unified-vms-setup.uvms", "p", "download")}', "hard-drive",
             sub="Signed in as Dimas Prasetyo · IT / System owner")
    frame(P, "07.4 · Export Setup File (.uvms) — Encrypted 25-Char Passphrase",
          page_frame("settings", "System settings", settings_page(), overlay='<div class="scrim"></div>' + ex),
          "System-owner-only export dialog: lets non-owners export topology safely while requiring an owner passphrase to include accounts and saved passwords.")

    # 07.5 Import setup file (.uvms) dry run (single focused dialog)
    conf = "".join(f'<div class="row g10" style="padding:8px 0;border-bottom:1px solid var(--bd2)">{ic(i, 15, t)}<div class="fx"><b>{a}</b><div class="sub">{b}</div></div>{r}</div>'
                   for i, t, a, b, r in (("circle-alert", "wa", "NVR Gedung A already exists", "Same serial L18652294. File has 192.168.1.65, here it is 192.168.1.64.", seg(["Keep mine", "Use file"], 0)),
                                         ("arrow-left-right", "ink", "CS KROYA changed address", "P2P Direct → P2P Relay in the file", seg(["Keep mine", "Use file"], 0)),
                                         ("triangle-alert", "wa", "System owner in file (non-owner import)", "dimas.p is System owner in the file. Non-owner Administrators demote imported owners to Administrator.", pill("Demoted", "wa")),
                                         ("check", "ok", "8 new devices · 49 cameras", "Passwords decrypted with the passphrase", pill("Ready", "ok"))))
    imb = (f'<div class="row g8">{pill("Dry run", "ac")}<span class="sub">Nothing changes until you press Import</span></div>{conf}'
           f'<div class="row g8"><div class="btn s">{ic("refresh-cw", 13)}Check connections (8)</div><span class="sub">5 reachable · 1 checking · 2 waiting</span></div>')
    im = dlg(365, 160, 710, 540, "Import setup file · unified-vms-setup.uvms", imb, f'{btn("Cancel", "g")}<span class="sp"></span>{btn("Import 8 devices", "p", "upload")}', "upload",
             sub="Exported 15 Dec 2026 by IT / System owner · 0.2.0")
    frame(P, "07.5 · Import Setup File (.uvms) — Dry-Run Collision & Demotion Preview",
          page_frame("settings", "System settings", settings_page(), overlay='<div class="scrim"></div>' + im),
          "Dry-run migration preview flags duplicate serials, address changes, and non-owner demotion before writing changes or batch-checking up to 64 hosts.")

    # 07.6 Software Update with export guard (single focused dialog)
    upd = (f'<div class="row g10"><div class="ib" style="width:40px;height:40px;background:var(--acb);color:var(--ink)">{ic("download", 20)}</div>'
           f'<div><div class="h2">Unified VMS 0.2.1</div><div class="sub">Released 16 Dec 2026 · 61 MB · signed and notarized</div></div></div>'
           f'<div class="col g4 t2 sm"><span>· Imou Talk no longer cuts out after 60 s</span><span>· Faster Dahua P2P relay start</span><span>· Fixes timeline gaps after DST change</span></div>'
           f'<div class="prog dn"><div class="row g8">{ic("check", 14, "ok")}<b>Downloaded and SHA-256 verified</b><span class="sp"></span><span class="mono sm">61 / 61 MB</span></div></div>'
           f'{note("wa", "An export is still running", "Lobi Utama · 21:39:40–21:44:40 · 64%. Restarting now would lose it.", "download")}')
    u = dlg(410, 195, 620, 470, "Software update", upd, f'{btn("Later", "g")}<span class="sp"></span>{btn("Cancel export and restart", "")}{btn("Restart when export finishes", "p", "timer")}', "download")
    frame(P, "07.6 · Software Update — SHA-256 Verified & Active Export Guard",
          page_frame("settings", "System settings", settings_page(), overlay='<div class="scrim"></div>' + u),
          "Updater verifies package SHA-256 checksums and detects active MP4 exports so operators can defer restart until clip saving finishes.")

    # 07.7 Destructive Confirmation pattern (single focused dialog)
    def confirm(x, y, title, body, act, icon="trash-2", extra=""):
        b = (f'<div class="row g12" style="align-items:flex-start"><div class="ib" style="width:36px;height:36px;border-radius:0;border:1px solid rgba(255,122,112,.4);background:var(--dab);color:var(--da)">{ic(icon, 18)}</div>'
             f'<div class="col g8 fx"><div class="h2">{title}</div><div class="t2 sm">{body}</div>{extra}</div></div>')
        return (f'<div class="dlg" style="left:{x}px;top:{y}px;width:480px"><div class="mb">{b}</div>'
                f'<div class="mf"><span class="sp"></span>{btn("Cancel", "g")}{btn(act, "d")}</div></div>')
    c1 = confirm(480, 275, "Remove NVR Gudang Patrol?", "Its 4 cameras leave every location and layout. Recordings stay on the device. Audit history is kept.",
                 "Remove device", extra=f'<div class="inp foc"><span>NVR Gudang Patrol</span></div><div class="sub">Type the device name to confirm</div>')
    frame(P, "07.7 · Destructive Confirmation — Remove Device (Type-to-Confirm)",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), overlay='<div class="scrim"></div>' + c1),
          "Standard destructive confirmation used across Device, Site, Location, Layout, and Reboot actions: clearly explains what is deleted vs preserved.")


f07()


# ═════════════════════════════ 02 · Auth & Bootstrap ══════════════════════════════════════════
def blueprint_bg(w=920, h=856, step=40):
    lines = [f'<line x1="{x}" y1="0" x2="{x}" y2="{h}" stroke="#262220" stroke-width="1"/>' for x in range(step, w, step)]
    lines += [f'<line x1="0" y1="{y}" x2="{w}" y2="{y}" stroke="#262220" stroke-width="1"/>' for y in range(step, h, step)]
    for x in (160, 440, 720):
        for y in (160, 440, 680):
            lines.append(f'<path d="M{x - 5} {y}h10M{x} {y - 5}v10" stroke="#3D3734" stroke-width="1"/>')
    return (f'<svg width="{w}" height="{h}" viewBox="0 0 {w} {h}" style="position:absolute;left:0;top:0;pointer-events:none;opacity:.55">'
            + "".join(lines) + "</svg>")


def auth_bar(tag, right_items):
    chips = "".join(f'<span class="row g6 xs mono t2">{x}</span>' for x in right_items)
    return (f'<div class="abar"><div class="logo" style="margin:0;width:24px;height:24px">{LOGO}</div>'
            f'<b class="sm">Unified VMS</b><span class="ver" style="margin:0">0.2.0</span><div class="vs"></div>'
            f'<span class="fk">{tag}</span><span class="sp"></span><div class="row g16">{chips}</div></div>')


def asset_uri(name):
    return "data:image/jpeg;base64," + base64.b64encode((ROOT / "assets" / name).read_bytes()).decode("ascii")


def f02():
    P = "P02_auth"

    # 02.1 first run: create system owner (editorial split stage + LAN discovery & local architecture)
    tabs_01 = '<div class="atabs"><div class="atab on"><span class="mono xs mu">01</span>Create System Owner</div><div class="atab"><span class="mono xs mu">02</span>Import .uvms Backup</div></div>'
    strength = ('<div class="col g8" style="background:var(--card);border:1px solid var(--bd2);padding:11px 13px">'
                '<div class="row g8"><span class="fk" style="color:var(--mu)">PASSWORD STRENGTH</span><span class="sp"></span>'
                '<span class="mono xs ok">GOOD · LOCAL ARGON2ID</span></div>'
                '<div style="display:grid;grid-template-columns:repeat(4,1fr);gap:4px">'
                '<div style="height:3px;background:var(--ok)"></div><div style="height:3px;background:var(--ok)"></div>'
                '<div style="height:3px;background:var(--ok)"></div><div style="height:3px;background:var(--bd)"></div></div>'
                '<div style="display:grid;grid-template-columns:1fr 1fr;gap:5px 12px">'
                + f'<div class="row g6 xs ok">{ic("check", 12)}At least 10 characters</div>'
                + f'<div class="row g6 xs ok">{ic("check", 12)}3 of 4 character types</div>'
                + f'<div class="row g6 xs ok">{ic("check", 12)}Keyring storage ready</div>'
                + f'<div class="row g6 xs mu">{ic("minus", 12)}Both passwords match</div></div></div>')
    left_01 = (f'<div class="aleft" style="gap:16px">{tabs_01}'
               f'<div style="margin-top:6px"><div class="fk" style="margin-bottom:5px">WORKSTATION CLAIM · STEP 1 OF 1</div>'
               f'<div class="atitle">Set up your control room</div>'
               f'<div class="t2 sm" style="margin-top:6px;line-height:18px">Create the initial <b>IT / System owner</b>. This account manages devices, users and setup files; administrators can\'t edit, reset or demote an owner.</div></div>'
               f'<div class="frm">{field("Username", "dimas.p", mono=True)}{field("Display name · audit log", "Dimas Prasetyo")}</div>'
               f'<div class="frm">{field("Password", "••••••••••••••", state="foc", icon="eye")}{field("Repeat password", ph="Type password again")}</div>'
               f'{strength}'
               f'<div class="col g10" style="margin-top:2px">{btn("Create owner &amp; enter workspace", "p w", "arrow-right", "height:36px")}'
               f'<div class="row g6 xs mu" style="justify-content:center"><span>Moving from another computer?</span>'
               f'<span class="btn lk sm" style="height:18px">Import a setup file (.uvms)</span></div></div>'
               f'<div class="sp"></div>'
               f'<div class="row g8 xs mu" style="padding-top:12px;border-top:1px solid var(--bd2)">'
               f'{ic("shield-check", 13, "ink")}<span>100% local installation · credentials never leave this computer</span></div></div>')
    right_01 = (f'<div class="aright" style="padding:20px 28px 22px;gap:12px">{blueprint_bg()}'
                f'<div class="row g8" style="position:relative;z-index:2"><span class="fk">FIG 01 // LOCAL 62-CH CONTROL NODE</span><span class="sp"></span>'
                f'<span class="chip">macOS Keychain · Active</span></div>'
                f'<div class="aart" style="position:relative;z-index:2"><img src="{asset_uri("auth-02-1-control-room.jpg")}" alt="Local CCTV control node" style="width:688px;height:688px;display:block"></div>'
                f'<div class="ahud" style="position:relative;z-index:2">{ic("hard-drive", 16, "ink")}'
                f'<div class="fx"><b class="sm">3 LAN recorders detected passively (33 ch ready)</b>'
                f'<div class="xs mu">Owner profile · local SQLite catalog · OS Keychain secrets · SHA-256 genesis audit log</div></div>'
                f'{pill("Zero cloud", "ok", True)}</div></div>')
    bar_01 = auth_bar("BOOTSTRAP · FIRST RUN", ('<span class="dot dok s"></span>OS KEYRING READY', 'HOST: MACBOOK-IT', 'STORAGE: LOCAL'))
    frame(P, "02.1 · First Run: Create System Owner", f'<div class="astage">{bar_01}<div class="abody">{left_01}{right_01}</div></div>',
          "Editorial split stage replaces a narrow floating box: live password strength grid on the left, passive LAN preview & security architecture on the right.")

    # 02.2 import .uvms + admin proof (single paste-friendly passphrase input + 5-segment progress + Codex vault art)
    tabs_02 = '<div class="atabs"><div class="atab"><span class="mono xs mu">01</span>Create System Owner</div><div class="atab on"><span class="mono xs mu">02</span>Import .uvms Backup</div></div>'
    seg5 = '<div style="display:grid;grid-template-columns:repeat(5,1fr);gap:5px;margin-top:6px">' + "".join('<div style="height:4px;background:var(--ok)"></div>' for _ in range(5)) + '</div>'
    left_02 = (f'<div class="aleft" style="gap:16px">{tabs_02}'
               f'<div style="margin-top:6px"><div class="fk" style="margin-bottom:5px">ENCRYPTED MIGRATION · TWO-KEY GATE</div>'
               f'<div class="atitle">Restore from a setup file</div>'
               f'<div class="t2 sm" style="margin-top:6px;line-height:18px">Paste the export passphrase to decrypt camera credentials, then verify an administrator inside the file.</div></div>'
               f'<div class="scan">{ic("hard-drive", 16, "ink")}<div class="fx"><b>unified-vms-setup.uvms</b><div class="xs mu">15 Dec 2026 · 22.4 KB · AES-256-GCM</div></div>{btn("Change", "s")}</div>'
               f'<div><div class="row g8" style="margin-bottom:5px"><span class="lbl" style="margin:0">Key 01 · Export passphrase (25 chars · paste friendly)</span><span class="sp"></span><span class="mono xs ok">25/25 UNLOCKED</span></div>'
               f'<div class="inp fill"><span class="mono b">7K2QX-M9D4P-RT3VW-ZB8NC-4HJ6F</span></div>{seg5}'
               f'<div class="hint ok">{ic("check", 12)}Passphrase accepted · 10 device passwords decrypted</div></div>'
               f'<div class="hr"></div>'
               f'<div><div class="fk" style="margin-bottom:8px">KEY 02 · PROVE ADMINISTRATOR IN FILE</div>'
               f'<div class="frm">{field("Username", "dimas.p", mono=True)}{field("Password", "••••••••••••", state="foc", icon="eye")}</div>'
               f'<div class="hint">{ic("shield-check", 12)}Land in the workspace under this verified account\'s role.</div></div>'
               f'<div class="row g8" style="margin-top:4px">{btn("Back", "g")}<span class="fx">{btn("Import &amp; sign in", "p w", "upload", "height:36px")}</span></div>'
               f'<div class="sp"></div>'
               f'<div class="row g8 xs mu" style="padding-top:12px;border-top:1px solid var(--bd2)">'
               f'{ic("lock", 13, "ink")}<span>Dry-run parity checked · encrypted secrets stay off disk until sign-in</span></div></div>')
    right_02 = (f'<div class="aright" style="padding:20px 28px 22px;gap:12px">{blueprint_bg()}'
                f'<div class="row g8" style="position:relative;z-index:2"><span class="fk">FIG 02 // .UVMS DUAL-KEY VAULT RESTORE</span><span class="sp"></span>'
                f'<span class="chip">AES-256-GCM · Argon2id</span></div>'
                f'<div class="aart" style="position:relative;z-index:2"><img src="{asset_uri("auth-02-2-uvms-vault.jpg")}" alt="Dual-key encrypted uvms vault" style="width:688px;height:688px;display:block"></div>'
                f'<div class="ahud" style="position:relative;z-index:2">{ic("shield-check", 16, "ok")}'
                f'<div class="fx"><b class="sm">5 sites · 10 devices · 62 cameras · 3 views + 1 tour</b>'
                f'<div class="xs mu">Key 01 unlocked · awaiting Key 02 admin proof before writing 10 passwords to macOS Keychain</div></div>'
                f'{pill("2-key gate", "ac")}</div></div>')
    bar_02 = auth_bar("BOOTSTRAP · SETUP FILE IMPORT", ('<span class="dot dok s"></span>FILE CHECKSUM OK', 'AES-256-GCM', 'ARGON2ID'))
    frame(P, "02.2 · First Run: Import .uvms + Admin Proof", f'<div class="astage">{bar_02}<div class="abody">{left_02}{right_02}</div></div>',
          "Unified paste-friendly 25-char passphrase field + 5-segment gauge on the left paired with the dual-key Codex Vault illustration on the right.")

    # 02.3 sign in — clean split shift handoff (no overlapping session-expired modal!)
    ops = "".join(f'<div class="optile{" on" if on else ""}">'
                  f'<div class="av" style="width:28px;height:28px;{"border-color:var(--ac);color:var(--ink)" if on else ""}">{av}</div>'
                  f'<div class="fx" style="min-width:0"><div class="sm b el">{nm}</div><div class="xs mu el">{rl}</div></div></div>'
                  for av, nm, rl, on in (("RK", "Rina Kurniawati", "Operator · Shift Malam", True),
                                         ("BS", "Budi Santoso", "Supervisor · Operasional", False),
                                         ("SW", "Sari Wulandari", "Administrator", False),
                                         ("DP", "Dimas Prasetyo", "IT / System owner", False)))
    left_03 = (f'<div class="aleft" style="width:548px;padding:38px 44px 26px;gap:16px">'
               f'<div><div class="fk" style="margin-bottom:5px">SHIFT HANDOFF · LOCAL OPERATOR</div>'
               f'<div class="atitle">Sign in</div>'
               f'<div class="t2 sm" style="margin-top:6px">Pick an operator profile on <b>MacBook-IT</b> or enter your local username below.</div></div>'
               f'<div><div class="lbl">Quick shift select</div><div class="opgrid">{ops}</div></div>'
               f'{field("Username", "rina.k", mono=True)}'
               f'{field("Password", ph="Enter password", err="Wrong username or password", icon="eye")}'
               f'<div style="margin-top:4px">{btn("Sign in to workspace", "p w", "arrow-right", "height:36px")}</div>'
               f'<div class="sp"></div>'
               f'<div class="col g8" style="padding-top:12px;border-top:1px solid var(--bd2)">'
               f'<div class="row g8 xs mu">{ic("clock", 13)}<span>Sessions stay unlocked for 12 hours; idle wall never stops recording.</span></div>'
               f'<div class="row g8 xs mu">{ic("info", 13)}<span>Forgot your password? Ask the System owner to issue a temporary reset.</span></div></div></div>')
    stat_cards = ('<div style="display:grid;grid-template-columns:repeat(3,1fr);gap:10px;position:relative;z-index:2">'
                  + "".join(f'<div class="card" style="padding:12px 14px"><div class="mono" style="font-size:20px;line-height:26px;font-weight:600">{v}</div>'
                            f'<div class="xs mu" style="margin-top:2px">{k}</div></div>'
                            for v, k in (("6 / 10", "Devices streaming in background"), ("4", "Devices flagged for admin review"), ("5 · 62 ch", "Local NVR &amp; P2P station catalog")))
                  + "</div>")
    four_tiles = "".join(f'<div style="background:#11100F;border:1px solid rgba(255,255,255,.08);padding:12px 14px;display:flex;flex-direction:column;gap:8px;justify-content:space-between;min-height:110px">'
                         f'<div class="row g8"><span class="dot {dot} s"></span><b class="sm">{ch}</b><span class="sp"></span><span class="mono xs mu">{lat}</span></div>'
                         f'<div class="row g8 xs mu"><span>{tr}</span><span class="sp"></span><span>Recording locally</span></div></div>'
                         for ch, lat, tr, dot in (("Channel 01 · Main Entry", "4 ms", "LAN · H.265", "dok"),
                                                  ("Channel 02 · Front Desk", "4 ms", "LAN · H.264", "dok"),
                                                  ("Channel 03 · Perimeter Gate", "6 ms", "LAN · H.265", "dok"),
                                                  ("Channel 04 · Relay Node", "46 ms", "P2P Direct", "dok")))
    right_03 = (f'<div class="aright" style="padding:26px 34px 28px;gap:16px">{blueprint_bg()}'
                f'<div class="row g8" style="position:relative;z-index:2"><span class="fk">WORKSTATION DAEMON · STANDBY STATUS</span>'
                f'<span class="sp"></span>{pill("Background engine healthy", "ok", True)}</div>'
                f'<div style="background:#090908;border:1px solid var(--bd);padding:14px;display:flex;flex-direction:column;gap:10px;position:relative;z-index:2">'
                f'<div class="row g8 mono xs mu"><span>STREAM ENGINE · 4 SAMPLE CHANNELS ACTIVE</span><span class="sp"></span><span>ENCRYPTED LOCAL CATALOG</span></div>'
                f'<div style="display:grid;grid-template-columns:1fr 1fr;gap:8px">{four_tiles}</div></div>'
                f'{stat_cards}'
                f'<div class="ahud" style="position:relative;z-index:2;margin-top:auto">{ic("shield-check", 16, "ink")}'
                f'<div class="fx"><b class="sm">Site names, camera labels &amp; RBAC rights load only after Argon2id verification</b>'
                f'<div class="xs mu">Workstation recordings keep running silently in the local service while gated.</div></div></div></div>')
    bar_03 = auth_bar("AUTHENTICATION · SHIFT SIGN IN", ('HOST: MACBOOK-IT', 'LOCAL ARGON2ID', '12H TOKEN WINDOW'))
    frame(P, "02.3 · Sign In — Operator Shift Handoff", f'<div class="astage">{bar_03}<div class="abody">{left_03}{right_03}</div></div>',
          "Clean sign-in flow: quick shift selector and inline error on the left; neutral background engine telemetry (zero pre-auth data leakage) on the right.")

    # 02.4 session expired — standalone screen over running 3x3 wall
    reauth = (f'<div class="dlg" style="left:470px;top:245px;width:500px;border-top:2px solid var(--ac);background:var(--card)">'
              f'<div class="mh" style="padding:12px 16px">{ic("clock", 16, "wa")}<h2>Your session ended</h2>'
              f'<span class="sp"></span>{pill("Wall live · 12h timeout", "ok", True)}</div>'
              f'<div class="mb" style="padding:16px 18px;gap:12px">'
              f'<div class="t2 sm">You were signed in for 12 hours. Sign in again to keep using controls; video kept playing and nothing was lost.</div>'
              f'<div class="row g10" style="padding:10px 12px;border:1px solid var(--bd2);background:var(--bg)">'
              f'<div class="av">DP</div><div class="fx"><b class="sm">Dimas Prasetyo</b><div class="xs mu">IT / System owner · controls locked until password</div></div>'
              f'{pill("6 / 10 up", "ok")}</div>'
              f'{field("Password for dimas.p", "", ph="Enter your password", state="foc", icon="eye")}</div>'
              f'<div class="mf" style="padding:12px 18px">{btn("Switch user", "s g", "log-out")}<span class="sp"></span>{btn("Unlock controls", "s p", "lock-open")}</div></div>')
    frame(P, "02.4 · Session Expired — 12h Re-Auth Over Live Wall",
          live_frame(free_tiles(0), drawer_html=drawer(0, default_drawer_body(FREE_SLOTS, "Lobi Utama")), insp=False,
                     overlay='<div class="scrim"></div>' + reauth),
          "Triggered after 12 hours: live video keeps playing behind the scrim so nothing is interrupted, and controls unlock immediately upon password re-entry.")

    # 02.5 keyring unavailable (non-overlapping split wizard + cleanly spaced right-hand fix popover)
    kp = f'<div class="kpill">{ic("triangle-alert", 14)}Passwords can\'t be saved</div>'
    ram_steps = "".join(f'<div style="padding:9px 10px;border:1px solid var(--bd2);background:var(--card)">'
                        f'<div class="row g6"><span class="fk">{k}</span><span class="sp"></span><span class="mono xs {cl}">{st}</span></div>'
                        f'<div class="xs t2" style="margin-top:4px;line-height:15px">{s}</div></div>'
                        for k, st, cl, s in (("01 · THIS SESSION", "RAM ONLY", "ok", "Live view, PTZ and playback work normally until you quit Unified VMS."),
                                             ("02 · AFTER RESTART", "PROMPTED", "wa", "Tile shows No password saved and asks you to sign the device back in."),
                                             ("03 · ONCE UNLOCKED", "PERSISTS", "ink", "Future saves write straight to your OS keychain with no manual export.")))
    pw_left = (f'<div class="col g12" style="flex:1;padding:18px 20px">'
               f'{field("Address", "192.168.1.71", mono=True)}'
               f'<div class="frm">{field("Username", "admin")}{field("Password", "••••••••••", icon="eye")}</div>'
               f'{check("Save the password on this computer", False, "Unavailable: no OS keyring daemon is running", dis=True)}'
               f'<div class="sp"></div>'
               f'{note("wa", "Stays connected while running", "Live connects now using session memory only.")}</div>')
    pw_right = (f'<div class="col g10" style="width:312px;background:var(--bg);border-left:1px solid var(--bd2);padding:16px 18px">'
                f'<div class="fk">SESSION IMPACT · NO KEYRING</div>{ram_steps}</div>')
    wz = (f'<div class="dlg" style="left:74px;top:178px;width:816px;height:496px">'
          f'<div class="mh">{ic("server", 17, "mu")}<h2>Add device · Hikvision Local</h2><div class="steps">{steps(2)}</div><div class="ib">{ic("x", 15)}</div></div>'
          f'<div class="row" style="flex:1;min-height:0;align-items:stretch">{pw_left}{pw_right}</div>'
          f'<div class="mf">{btn("Back", "g")}<span class="sp"></span>{btn("Connect without saving", "p", "arrow-right")}</div></div>')
    help_ = pop(930, 56, 440,
                f'<div class="poph">{ic("key-round", 15, "wa")}OS keyring is locked<span class="sp"></span>{pill("Secret Service", "wa")}</div>'
                f'<div class="col g12" style="padding:14px 16px">'
                f'<div class="t2 sm">Unified VMS never stores camera passwords in plaintext config files. Unlock your keyring daemon to persist credentials.</div>'
                + "".join(f'<div class="row g8 sm" style="padding:7px 9px;background:var(--bg);border:1px solid var(--bd2)"><span class="slot">{i}</span><span class="fx">{t}</span></div>'
                          for i, t in ((1, "Install GNOME Keyring or KWallet"),
                                       (2, "Unlock it at sign-in (or set an empty login keyring)"),
                                       (3, "Press Retry below · no app restart needed")))
                + f'<div class="row g8">{btn("Retry keyring", "s p fx", "refresh-cw")}{btn("Copy diagnostics", "s", "copy")}</div></div>')
    frame(P, "02.5 · OS Keyring Unavailable Guard",
          page_frame("fleet", "Devices &amp; fleet health", fleet_page(), right_extra=kp, overlay='<div class="scrim"></div>' + wz + help_),
          "When the OS credential store is locked, devices still work in session memory while showing clear remediation steps without overlapping dialogs.")


f02()


# ═════════════════════════════ 00 · Flows & IA ═════════════════════════════════════════════════
def chain(*states):
    out = []
    for i, s in enumerate(states):
        if i:
            out.append(f'<span class="ar">{ic("arrow-right", 11)}</span>')
        out.append(f"<b>{s}</b>")
    return f'<div class="st wrap" style="row-gap:4px">{"".join(out)}</div>'


DOMAINS = [
    ("F1", "Auth & first run", "02.1–02.5", [("Launch", "First run?", "Create owner"), ("Launch", "Import .uvms", "Admin proof"), ("Sign in", "12 h session", "02.4", "Unlock")],
     "Keyring missing → kpill + session-only passwords"),
    ("F2", "Live wall & views", "03.1–03.9", [("Free / Location / Layout", "Select tile", "Tools"), ("Tools", "Maximize 1×1", "Restore 3×3"), ("Any nav", "Tool cleanup", "Toast if Talk ended")],
     "Tools: PTZ · Talk 2:00 · Zoom · Audio · HD · Snapshot"),
    ("F3", "Playback & export", "04.1–04.3", [("live", "single", "sync"), ("Playhead", "Export", "MP4 + SHA-256"), ("Back to live", "live (rec cleared)")],
     "One rec.position playhead for all three"),
    ("F4", "Devices & fleet health", "03.4 · 05.1–05.8", [("Brand", "Connect", "Review", "Saved"), ("Pulse", "Attention", "Fix inline"), ("Locked", "Shield", "Countdown", "Retry once")],
     "Shield shared by Wizard, Edit, Attention, Check all, Playback"),
    ("F5", "Events & alarms", "06.1–06.3", [("Watch 2/3", "Alarm", "Toast + flash"), ("Play 10 s before", "F3 single"), ("Filter", "Auto-search", "Cancel")],
     "Only Hik/Dahua local send alarms"),
    ("F6", "Users & RBAC", "07.1", [("User", "Role ceiling", "Per-site rights"), ("Administrator", "System owner", "Read-only")],
     "Snapshot is its own right"),
    ("F7", "Audit trail", "07.2", [("Change", "Audit row", "Hash chain"), ("Verify chain", "OK or broken at #n"), ("Filter", "Export CSV")],
     "Each row stores sha256(prev + row)"),
    ("F8", "System & setup file", "07.3–07.7", [("Export .uvms", "Passphrase"), ("Import", "Dry run", "Check connections"), ("Update", "SHA-256", "Export guard", "Restart")],
     "Users + passwords in .uvms: System owner only"),
]


DEVICE_PROBLEMS = [
    ("Unreachable", "Offline", "Check now"), ("NameNotFound", "Offline", "Edit address"), ("Refused", "Offline", "Edit ports"),
    ("Tls", "Error", "Turn off HTTPS"), ("CredentialsRejected", "Wrong password", "Edit connection"), ("Locked", "Locked out", "Shield countdown"),
    ("AccessDenied", "Error", "Use an admin account"), ("ApiUnavailable", "Error", "Enable ISAPI / CGI"), ("WrongBrand", "Error", "Switch brand"),
    ("HttpsRequired", "Error", "Turn on HTTPS"), ("UnsupportedAuth", "Basic auth", "Set Digest"), ("RtspUnavailable", "Offline", "Check RTSP port"),
    ("RtspTimeout", "Reconnecting", "Auto retry"), ("StreamNotFound", "Error", "Pick channel / path"), ("DeviceBusy", "Reconnecting", "Retry · use SD"),
    ("PasswordMissing", "No password", "Add password"), ("SecretStoreUnavailable", "Keyring kpill", "Retry keyring"), ("NotSignedIn", "Session expired", "Sign in"),
    ("NotAllowed", "Recordings only", "Ask an admin"), ("Other", "Error", "Copy diagnostics"),
]


def problems_grid():
    return ('<div style="display:grid;grid-template-columns:repeat(5,1fr);gap:6px">'
            + "".join(f'<div class="row g6 sm" style="padding:5px 8px;border-radius:0;background:var(--card);border:1px solid var(--bd2)">'
                      f'<span class="mono xs mu">{i:02d}</span><b class="el">{v}</b><span class="sp"></span><span class="xs t2 nw">{st}</span></div>'
                      for i, (v, st, _) in enumerate(DEVICE_PROBLEMS, 1)) + "</div>")


def f00():
    P = "P00_flows"
    spine = ('<div class="row g8" style="padding:10px 14px;border-radius:0;background:var(--card);border:1px dashed var(--bd)">'
             f'<span class="fk nw">Entry points</span>{ic("chevron-right", 13, "mu")}'
             + f'{ic("chevron-right", 13, "mu")}'.join(f'<span class="chip on">{x}</span>' for x in ("App launch → F1", "Sign-in lands on F2 Live", "Rail: Live · Events · Devices · Users · Audit",
                                                                                                    "Bar: Pulse → F4 · Alarms → F5 · ⌘K → anything", "Settings → F8"))
             + "</div>")
    cards = []
    for i, (k, t, scr, chains, foot) in enumerate(DOMAINS):
        x, y = 40 + (i % 4) * 343, 196 + (i // 4) * 300
        cards.append(f'<div class="fcard" style="left:{x}px;top:{y}px;width:327px;height:282px"><div class="row g8"><span class="fk">{k}</span><b class="lg">{t}</b>'
                     f'<span class="sp"></span><span class="chip">{scr}</span></div>' + "".join(chain(*c) for c in chains)
                     + f'<div class="sp"></div><div class="sub row g6">{ic("info", 12)}{foot}</div></div>')
    hand = ('<div class="row g8 wrap" style="position:absolute;left:40px;top:800px;right:40px">'
            '<span class="b">Cross-domain hand-offs</span>'
            + "".join(f'<span class="st"><b>{a}</b><span class="ar">{ic("arrow-right", 11)}</span>{b}</span>' for a, b in
                      (("F1", "F2 after sign-in"), ("F2", "F4 fix from a tile"), ("F5", "F3 Play 10 s before"), ("F2", "F3 Playback on tile"),
                       ("F8", "F4 check imported devices"), ("F6", "gates F2–F8 by role"), ("F3", "F8 export guard")))
            + "</div>")
    body = (f'<div class="doc"><div><div class="dtitle">Master feature flow map · 8 domains</div><div class="dsub">Every flow in the overhaul, '
            f'grouped as the app is used. State chains read left to right; chips name the frames that show them.</div></div>{spine}</div>' + "".join(cards) + hand)
    frame(P, "00.1 · Master 8-Domain Feature Flow Map", body, "F1–F8 with their state chains and the hand-offs between them. FLOWS.md has the full transition tables.")

    # 00.2 RBAC + capability truth table
    roles = ["Operator", "Supervisor", "Administrator", "IT / System owner"]
    rb = ('<div class="mx"><div class="mxr h"><div style="width:150px">Action</div>' + "".join(f'<div style="width:112px;text-align:center">{r}</div>' for r in roles) + "</div>"
          + "".join(f'<div class="mxr" style="min-height:26px"><div style="width:150px">{a}</div>' + "".join(f'<div style="width:112px;text-align:center" class="{"yes" if i < ROLE_CAP[r] else "no"}">{"✓" if i < ROLE_CAP[r] else "–"}</div>' for r in roles) + "</div>"
                    for i, a in enumerate(ACTIONS))
          + '<div class="mxr" style="min-height:26px"><div style="width:150px" class="mu">Scope</div><div style="width:224px;text-align:center" class="t2">Site or camera</div>'
            '<div style="width:224px;text-align:center" class="t2">Implicitly global</div></div></div>')
    rules = ('<div class="col g8" style="width:420px">' + "".join(f'<div class="row g8" style="align-items:flex-start">{ic(i, 15, c)}<div class="sm"><b>{t}</b><div class="sub">{s}</div></div></div>'
             for i, c, t, s in (("shield-check", "ink", "System owner boundaries", "Created at first run or assigned by another System owner. Administrators can't create, edit, reset or demote owners."),
                                ("users", "ink", "Admins manage everyone else", "Administrators can't create, edit, reset or disable a System owner."),
                                ("hard-drive", "ink", ".uvms users + saved passwords", "Only a System owner may include them in an export; non-owner imports demote owners to Administrator."),
                                ("camera", "ink", "Snapshot is its own right", "Operators keep Snapshot; Export needs Supervisor."),
                                ("lock", "ink", "Gating is visible", "Disabled tools explain the missing right; pages beyond the role are hidden from the rail.")))
             + "</div>")
    capcols = ["Live", "Rec", "Export", "PTZ", "Talk", "Alarms", "Tools"]
    rowsd = [("Hikvision Local", "hikLocal", "LAN · ISAPI + RTSP"), ("Hik-Connect", "hikCloud", "Cloud · OpenAPI"), ("Dahua Local", "dahuaLocal", "LAN · CGI + RTSP"),
             ("Dahua P2P", "dahuaP2P", "Serial · P2P direct / relay"), ("Imou", "imou", "Serial + safety code · P2P"), ("EZVIZ Local", "ezvizLocal", "LAN · RTSP + verification code"),
             ("EZVIZ Cloud", "ezvizCloud", "Cloud · Open API")]
    ct = ('<div class="mx"><div class="mxr h"><div style="width:160px">Connection mode</div>' + "".join(f'<div style="width:70px;text-align:center">{c}</div>' for c in capcols)
          + '<div style="width:250px">Transport / pairing</div></div>'
          + "".join(f'<div class="mxr" style="min-height:26px"><div style="width:160px" class="b">{n}</div>' + "".join(f'<div style="width:70px;text-align:center" class="{"yes" if c in MODES[m]["caps"] else "no"}">{"✓" if c in MODES[m]["caps"] else "–"}</div>' for c in capcols)
                    + f'<div style="width:250px" class="t2">{tr}</div></div>' for n, m, tr in rowsd)
          + '<div class="mxr" style="opacity:.6;min-height:26px"><div style="width:160px" class="b">Generic RTSP</div>' + "".join(f'<div style="width:70px;text-align:center" class="{"yes" if c == "Live" else "no"}">{"✓" if c == "Live" else "–"}</div>' for c in capcols)
          + '<div style="width:250px" class="t2">Legacy catalog only · not in wizard</div></div></div>')
    body = (f'<div class="doc" style="gap:12px"><div><div class="dtitle">Who can do what · what each device can do</div><div class="dsub">Role ceilings from vms-domain permission.rs; '
            f'capabilities from the connection-mode truth table (GROUNDING §3). The UI never offers a tool that either table forbids.</div></div>'
            f'<div class="row g24" style="align-items:flex-start">{rb}{rules}</div><div class="h2">7-vendor capability truth table + Generic RTSP</div>{ct}'
            f'<div class="h2">20 DeviceProblem variants → tile state · one fix</div>{problems_grid()}</div>')
    frame(P, "00.2 · RBAC Matrix & 7-Vendor Capability Truth Table", body, "4 roles × 8 actions (Snapshot included) and the 7 + 1 connection modes. FLOWS.md mirrors both tables.")

    # 00.3 legacy vs overhaul
    def wf(title, bars, total, note_):
        y, out = 0, []
        for lab, h, tone in bars:
            out.append(f'<div style="position:absolute;left:0;right:0;top:{y}px;height:{h}px;background:{tone};border-bottom:1px solid var(--bd);display:flex;align-items:center;padding:0 10px" class="sm">'
                       f'<span class="fx">{lab}</span><span class="mono mu">{h} px</span></div>')
            y += h
        out.append(f'<div style="position:absolute;left:0;right:0;top:{y}px;bottom:0;background:#090908;display:flex;align-items:center;justify-content:center;color:#BEB7B1" class="sm">Video · {total}</div>')
        return (f'<div class="col g8" style="flex:1"><div class="row g8"><b>{title}</b><span class="sub">{note_}</span></div>'
                f'<div style="position:relative;height:250px;border:1px solid var(--bd);border-radius:0;overflow:hidden">{"".join(out)}</div></div>')
    legacy = wf("Legacy", [("App nav", 56, "var(--rs)"), ("Health + grid row", 24, "var(--hv)"), ("View bar", 52, "var(--rs)"), ("Status strip", 28, "var(--hv)")], "below 160 px of chrome", "4 stacked bars")
    over = wf("Overhaul", [("One bar: views · pulse · grid · alarms · ⌘K", 48, "var(--rs)")], "+112 px of video", "1 bar + rail")
    fixes = [("Grid switch rebuilt the wall; 1×1 lost the other tiles", "1×1 maximize keeps the 8 others; Esc restores", "03.7"),
             ("PTZ / Talk kept running after leaving the view", "Tool cleanup on every navigation, page and view change", "03.6"),
             ("Back to live left the wall in single playback", "Truthful live | single | sync state machine", "04.2"),
             ("Retries kept hitting a locked NVR, restarting its timer", "Lockout shield shared by 5 entry points, with countdown", "05.5"),
             ("Errors were raw codes (401, 0x1F)", "20 DeviceProblem variants → plain cause + one fix", "01.3"),
             ("Health hidden in a 24 px strip", "Bounded pulse 62 cams · 5/10 OK · 5 attention + drawer", "03.4"),
             ("Alarm bell with no source", "Alarms · 2 NVR pill: unseen count and watched recorders", "06.1"),
             ("HTTPS toggle did nothing visible", "HTTPS on disables Talk and says why", "05.7"),
             ("Any role saw every page; buttons failed on click", "Rail and tools gated by role, with reasons", "07.1"),
             ("Update could kill a running export", "Export guard: restart when export finishes", "07.6"),
             ("Export was clickable with an empty range", "Export disabled until In < Out; reason shown", "04.1"),
             ("Edit connection accepted any code", "Same shield and tries-left counter as the wizard", "05.5"),
             ("Location edits saved instantly, no way back", "Locked by default; Save / Discard; delete confirms", "07.7"),
             ("Setup file, update and sign-out were stubs", "Real dialogs with dry run, SHA-256 and guards", "07.5")]
    ft = ('<div class="mx"><div class="mxr h"><div style="width:470px">Legacy problem</div><div style="width:560px">Overhaul fix</div><div style="width:80px">Frame</div></div>'
          + "".join(f'<div class="mxr"><div style="width:470px;white-space:normal" class="t2">{a}</div><div style="width:560px;white-space:normal">{b}</div><div style="width:80px" class="mono ink">{c}</div></div>' for a, b, c in fixes)
          + "</div>")
    body = (f'<div class="doc" style="gap:14px"><div><div class="dtitle">Legacy vs overhaul</div><div class="dsub">Information architecture and the UX bugs the overhaul closes.</div></div>'
            f'<div class="row g24">{legacy}{over}</div>{ft}</div>')
    frame(P, "00.3 · Legacy vs Overhaul IA & UX Fixes", body, "160 px of stacked chrome become one 48 px bar. Fourteen legacy bugs and the frame that shows each fix.")


# ═════════════════════════════ 01 · Design System ═════════════════════════════════════════════
def _lum(hexc):
    r, g, b = (int(hexc[i:i + 2], 16) / 255 for i in (1, 3, 5))
    f = lambda c: c / 12.92 if c <= .03928 else ((c + .055) / 1.055) ** 2.4
    return .2126 * f(r) + .7152 * f(g) + .0722 * f(b)


def contrast(a, b):
    la, lb = sorted((_lum(a), _lum(b)), reverse=True)
    return (la + .05) / (lb + .05)


DARK = [("bg_deep", "#0C0B0A"), ("bg", "#121110"), ("card", "#171514"), ("raised", "#1E1B19"), ("hover", "#262220"), ("border", "#3D3734"), ("selected", "#2A1C14"),
        ("text", "#FDFCFB"), ("text_2", "#C4BCB6"), ("muted", "#9C938D"), ("accent", "#FF5A00"), ("accent_ink", "#FF945C"), ("ok", "#5EC96F"), ("warn", "#EDAA3B"),
        ("danger", "#FF7A70"), ("danger_fill", "#C92A1D")]
LIGHT = [("bg_deep", "#FFFFFF"), ("bg", "#F6F4F2"), ("card", "#FFFFFF"), ("raised", "#F1EEEB"), ("hover", "#E8E3DF"), ("border", "#C9C1BA"), ("selected", "#F7EAE2"),
         ("text", "#1D1A18"), ("text_2", "#524A45"), ("muted", "#695F5A"), ("accent", "#FF5A00"), ("accent_ink", "#A63A00"), ("ok", "#266E2C"), ("warn", "#824F05"),
         ("danger", "#AD2215"), ("danger_fill", "#C92A1D")]
VIDEO = [("video_wall", "#090908"), ("video_tile", "#11100F"), ("video_text", "#F7F5F3"), ("video_muted", "#BEB7B1"), ("selection", "#FF5A00"), ("empty_hint", "#A39B95")]
TINT = {"dark": dict(ok=.12, warn=.13, danger=.12, accent=.16), "light": dict(ok=.10, warn=.11, danger=.08, accent=.09)}


def _mix(fg, bg, a):
    f, b = ([int(c[i:i + 2], 16) for i in (1, 3, 5)] for c in (fg, bg))
    return "#" + "".join(f"{round(f[i] * a + b[i] * (1 - a)):02X}" for i in range(3))


def contrast_pairs():
    """Every text-on-surface pairing the kit uses, as (theme, foreground, surface, ratio)."""
    rows = []
    for th, pal in (("dark", dict(DARK)), ("light", dict(LIGHT))):
        for fg in ("text", "text_2", "muted", "accent_ink", "ok", "warn", "danger"):
            rows += [(th, fg, s, contrast(pal[fg], pal[s])) for s in ("bg_deep", "bg", "card", "raised", "hover", "selected")]
        for k in ("ok", "warn", "danger"):
            rows += [(th, f"{k} on {k}_bg", s, contrast(pal[k], _mix(pal[k], pal[s], TINT[th][k]))) for s in ("bg", "card", "raised")]
        rows += [(th, "accent_ink on accent_bg", s, contrast(pal["accent_ink"], _mix(pal["accent"], pal[s], TINT[th]["accent"]))) for s in ("bg", "card")]
        rows += [(th, f"on_{n} on {n}", "fill", contrast("#0A0500" if n != "danger_fill" else "#FFFFFF", c)) for n, c in (("accent", pal["accent"]), ("accent_hover", "#E04F00"), ("danger_fill", pal["danger_fill"]))]
    v, scrim = dict(VIDEO), _mix("#090908", "#9E9791", .84)  # HUD scrim over a bright scene
    rows += [("video", fg, "tile", contrast(v[fg], v["video_tile"])) for fg in ("video_text", "video_muted", "empty_hint")]
    rows += [("video", fg, "HUD over bright scene", contrast(v[fg], scrim)) for fg in ("video_text", "video_muted")]
    rows += [("video", n, "fill", contrast(a, b)) for n, a, b in (("talk badge", "#1A0605", "#FF7A70"), ("active HUD button", "#0A0500", "#FF5A00"),
                                                                  ("replay badge", "#FFE4D4", "#4A200A"), ("sync bar", "#FFE4D4", "#241208"),
                                                                  ("count badge", "#1A0605", "#FF7A70"))]
    return rows


def swatches(pal, bgc, label):
    fg_tokens = {"text", "text_2", "muted", "accent_ink", "ok", "warn", "danger"}
    out = []
    for n, h in pal:
        if n in fg_tokens:
            r = contrast(h, bgc)
            ratio = f'<span class="{"ok" if r >= 4.5 else "da"}">{r:.1f}:1</span>'
        elif n == "accent":
            ratio = f'<span class="ok">black {contrast("#0A0500", h):.2f}:1</span>'
        elif n == "danger_fill":
            ratio = f'<span class="ok">white {contrast("#FFFFFF", h):.2f}:1</span>'
        else:
            ratio = '<span class="mu">surface</span>'
        out.append(f'<div class="col g2" style="width:136px"><div class="swc" style="background:{h};height:44px;margin-bottom:4px"></div><b class="sm">{n}</b>'
                   f'<span class="mono xs t2">{h}</span><span class="mono xs">{ratio}</span></div>')
    return f'<div class="col g8"><div class="h2">{label}</div><div class="row g10 wrap" style="row-gap:12px">{"".join(out)}</div></div>'


def f01():
    P = "P01_design_system"
    vid = "".join(f'<div class="col g4" style="width:136px"><div class="swc" style="background:{h}"></div><b class="sm">{n}</b><span class="mono xs t2">{h}</span></div>' for n, h in VIDEO)
    type_ = ('<div class="col g6"><div class="h2">Type · Geist / Inter · Geist Mono / Menlo</div>'
             + "".join(f'<div class="row g16"><span class="mono xs mu" style="width:136px">{k}</span><span style="{s}">{t}</span></div>' for k, s, t in
                       (("Title 23/29 500", "font-size:23px;line-height:29px;font-weight:500;letter-spacing:-0.02em", "Devices &amp; fleet health"),
                        ("Heading 15/20 600", "font-size:15px;line-height:20px;font-weight:600", "Add device · Review"),
                        ("Body 13/18 400", "font-size:13px;line-height:18px", "Wrong username or password. 2 tries left."),
                        ("Eyebrow 10.5 MONO", f"font:600 10.5px/14px {MONO};letter-spacing:0.06em;text-transform:uppercase;color:var(--mu)", "KANTOR PUSAT · 33 CAMS · LIVE"),
                        ("Mono 11–13 tnum", f"font:600 13px/18px {MONO}", "62 cams · 5/10 OK · 17:46 · 9f2c41e0")))
             + "</div>")
    left = f'<div class="col g16" style="width:740px">{swatches(DARK, "#121110", "Dark (default · Factory warm carbon) · ratios on bg #121110")}<div class="col g8"><div class="h2">Video surface · both themes</div><div class="row g10">{vid}</div></div></div>'
    right = (f'<div class="col g16" style="width:600px"><div class="card" style="padding:14px 16px;background:#F6F4F2;color:#1D1A18;border-color:#E2DCD7">'
             f'<div class="col g8"><div class="h2">Light parity (warm paper) · ratios on bg #F6F4F2</div><div class="row g10 wrap" style="row-gap:12px">'
             + "".join(f'<div class="col g4" style="width:100px"><div class="swc" style="background:{h};height:34px;border-color:#E2DCD7"></div><b class="xs">{n}</b>'
                       f'<span class="mono xs" style="color:#524A45">{h}</span><span class="mono xs" style="color:#266E2C">{(format(contrast(h, "#F6F4F2"), ".1f") + ":1") if n in ("text", "text_2", "muted", "accent_ink", "ok", "warn", "danger") else ("black " + format(contrast("#0A0500", h), ".2f") + ":1") if n == "accent" else ("white " + format(contrast("#FFFFFF", h), ".2f") + ":1") if n == "danger_fill" else "&#160;"}</span></div>'
                       for n, h in LIGHT) + '</div></div></div>' + type_ + "</div>")
    body = (f'<div class="doc" style="gap:14px"><div><div class="dtitle">Color tokens + typography · Factory core-v2 sharp</div><div class="dsub">1:1 with the GPUI Palette in apps/desktop/src/theme.rs '
            f'(field names kept). Every text, badge and pill pairing is ≥ 4.5:1; primary #FF5A00 uses #0A0500 ink (6.49:1) and zero rounded corners (DESIGN_SPEC §2–6).</div></div>'
            f'<div class="row g24" style="align-items:flex-start">{left}{right}</div></div>')
    frame(P, "01.1 · Dark & Light Color Tokens + Typography", body, "Dark warm-carbon first, warm-paper light at parity, Factory Blaze Orange #FF5A00 accent. Contrast ratios computed by build.py.")

    # 01.2 component kit
    def sec(title, inner, w, h):
        return f'<div class="card" style="width:{w}px;height:{h}px;padding:12px 14px;display:flex;flex-direction:column;gap:10px;overflow:hidden"><div class="ulab" style="margin:0">{title}</div>{inner}</div>'
    buttons = (f'<div class="row g8 wrap">{btn("Primary", "p")}{btn("Default")}{btn("Ghost", "g")}{btn("Remove device", "d")}{btn("Delete", "dt", "trash-2")}{btn("Disabled", "off")}'
               f'{btn("Small", "s")}{btn("Link", "lk")}</div><div class="row g8">{seg(["1 h", "6 h", "24 h"], 0)}{tog("HTTPS", True)}{tog("Sound", False)}{check("Snapshot", True)}</div>')
    inputs = (f'<div class="frm">{field("Default", ph="Address or hostname")}{field("Focus", "192.168.1.64", state="foc", mono=True)}'
              f'{field("Error", "admin", err="Wrong username or password")}{field("Filled from label", "9K01A2BPAG00499", state="fill", mono=True, hint="From QR")}</div>')
    pills = (f'<div class="row g6 wrap">{pill("OK", "ok", True)}{pill("Relay · slow", "wa", True)}{pill("Offline", "da", True)}{pill("Dry run", "ac")}{pill("MP4")}'
             f'<span class="chip">Rec</span><span class="chip off">Talk</span><span class="chip on">PTZ</span></div>'
             f'<div class="row g6 wrap" style="background:#11100F;padding:8px;border:1px solid var(--bd2);border-radius:0"><span class="bdg acc">REC 21:43:26</span><span class="bdg red">Talk 1:42</span>'
             f'<span class="bdg amb">Relay · 480 ms</span><span class="bdg gr">Recordings only</span><span class="bdg">2×</span></div>'
             f'<div class="row g8">{pulse()}{apill(3)}</div>')
    tdemo = f'<div style="height:230px;display:grid">{tile(G("gedung", "Lobi Utama"), "live", sel=True)}</div>'
    tl = f'{legend()}{timeline(62, (66, "21:39:40"), in_out=(58, 66))}'
    drw = (f'<div style="background:var(--bg);border:1px solid var(--bd2);border-radius:0;padding:4px 6px">{spills(1)}<div style="height:6px"></div>'
           + dev_row(DEV["gudang"]) + dev_row(DEV["gedung"], open_=True) + cam_row("Lobi Utama", 1, True) + cam_row("Resepsionis", 2) + "</div>")
    notes_ = note("da", "The device has blocked this computer", "Try again in 17:46.", "shield-alert")
    toasts_ = toast("Intrusion · Pintu Belakang", "NVR Gedung A · 22:13:20", True)
    body = (f'<div class="doc" style="gap:12px"><div><div class="dtitle">Core component kit · Sharp 0 px geometry</div><div class="dsub">Zero rounded corners (0 px across cards, buttons, inputs, badges &amp; modals) · 1 px structural borders · controls 30 px (26 small) · '
            f'icons Lucide 16 px, stroke 1.75.</div></div>'
            f'<div class="row g12" style="align-items:flex-start">'
            f'<div class="col g12">{sec("Buttons · segmented · toggles", buttons, 520, 166)}{sec("Inputs", inputs, 520, 200)}{sec("Badges · chips · video HUD · bar indicators", pills, 520, 160)}'
            f'{sec("Note · toast", notes_ + toasts_, 520, 170)}</div>'
            f'<div class="col g12">{sec("Tile HUD (selected)", tdemo, 420, 274)}{sec("Drawer rows · smart tabs", drw, 420, 248)}{sec("Dialog", dlg_mini(), 420, 196)}</div>'
            f'<div class="col g12">{sec("Timeline · kinds · I/O range", tl, 360, 150)}{sec("Inspector · quick controls", inspector_mini(), 360, 300)}{sec("Palette row · kbd", palette_mini(), 360, 266)}</div>'
            f'</div></div>')
    frame(P, "01.2 · Core Component Kit (Tile HUD, Timeline, Badges, Drawers, Dialogs)", body, "Core UI components built to the Factory sharp dark theme tokens. Light theme uses identical layout geometry.")

    # 01.3 Camera Tile States (12 Variants Reference Sheet)
    talk_b = f'<span class="bdg red">{ic("mic", 11)}Talk 1:42</span><span class="bdg">{ic("move", 11)}PTZ</span>'
    cells = [
        ("01", "Empty", "Locked view (left) and unlocked + selected (dashed orange, right).",
         D("row g2", D("", empty_tile(locked=True, label="Empty"), style="flex:1;display:grid"), D("", '<div class="tile tpad"><div class="temp sel">' + ic("plus", 16) + '<b>Selected</b><span>Double-click a camera</span></div></div>', style="flex:1;display:grid"), style="height:100%;background:#090908;align-items:stretch")),
        ("02", "Live", "Selected: orange ring, HUD with stream stats and 7 tools.", tile(G("gedung", "Lobi Utama"), "live", sel=True)),
        ("03", "Connecting", "Spinner, transport named. No scene yet.", tile(G("kroya", "CAM 5"), "connecting")),
        ("04", "Reconnecting", "Last frame dimmed, reason + next try.", tile(G("patrol", "Teras"), "reconnecting")),
        ("05", "Stalled", "Frozen frame, time of last frame, Reconnect.", tile(G("parkir", "Loading Dock"), "stalled")),
        ("06", "Offline", "Device unreachable; Check now asks once.", tile(G("babakan", "Kasir Babakan"), "offline")),
        ("07", "Wrong password (held)", "Admin: Edit connection. Operator: \"Ask an administrator\".", tile(G("ezviz", "EZVIZ Pintu Gudang"), "wrong_admin")),
        ("08", "Locked out", "Countdown from the device; retries are blocked.", tile(G("gudang", "CAM 2"), "locked")),
        ("09", "Basic auth unsupported", "Copy names the device-side fix.", tile(G("kroya", "CAM 7"), "basic")),
        ("10", "Recordings only", "Grey dot; Playback shortcut stays.", tile(G("gedung", "Ruang Arsip"), "recordings")),
        ("11", "PTZ + Talk active", "Red ring, Talk countdown, PTZ pad.", tile(G("imoub", "Imou Gang Belakang"), "live", sel=True, ring="red",
                                                                          badges=talk_b, on=("Talk", "PTZ"), extra=ptz_pad(label="PTZ"))),
        ("12", "Digital zoom 2× / 4×", "Zoom pill, pan pad; resets on view change.", tile(G("parkir", "Gerbang Masuk"), "live",
                                                                                     badges='<span class="bdg acc">' + ic("zoom-in", 11) + '4×</span>', extra=pan_pad())),
    ]
    tgrid = "".join(f'<div class="col g6"><div style="height:196px;display:grid;border-radius:0;overflow:hidden">{t}</div>'
                    f'<div class="row g6"><span class="fk">{k}</span><b class="nw">{n}</b></div><div class="sub" style="margin-top:-3px">{s}</div></div>'
                    for k, n, s, t in cells)
    t_body = (f'<div class="doc"><div><div class="dtitle">Camera tile visual states (12 variants)</div><div class="dsub">One deterministic tile renderer: every state shows clear operational cause and at most one permitted recovery action. '
              f'Video surface stays #090908 / #11100F in both themes (≥ 7:1 contrast).</div></div>'
              f'<div style="display:grid;grid-template-columns:repeat(4,1fr);gap:18px 16px">{tgrid}</div></div>')
    frame(P, "01.3 · Camera Tile States — All 12 Visual Variants", t_body,
          "Complete camera tile specification matrix moved to Design System so Live Workspace remains 100% real clickable screens.")


def dlg_mini():
    return (f'<div style="border:1px solid var(--bd);border-radius:0;background:var(--card);overflow:hidden"><div class="mh" style="padding:9px 12px">{ic("trash-2", 15, "da")}'
            f'<h2 style="font-size:13.5px">Delete location?</h2><span class="sp"></span>{ic("x", 14, "mu")}</div>'
            f'<div class="sm t2" style="padding:10px 12px">Cameras are unaffected; only the grouping goes.</div>'
            f'<div class="mf" style="padding:9px 12px">{btn("Cancel", "s g")}<span class="sp"></span>{btn("Delete location", "s d")}</div></div>')


def inspector_mini():
    q = [("volume-2", "Audio", "ac"), ("mic", "Talk 1:42", "on"), ("camera", "Snapshot", ""), ("zoom-in", "Zoom 2×", "ac"), ("move", "PTZ", ""), ("download", "Export", "")]
    return ('<div class="agrid">' + "".join(f'<div class="{k}">{ic(i, 16)}{l}</div>' for i, l, k in q) + "</div>"
            + f'<div class="mu">{spark(330, 40)}</div>' + "".join(f'<div class="kv"><span>{k}</span><span class="mono">{v}</span></div>' for k, v in (("Latency", "62 ms"), ("Bitrate", "384 kbps · SD"))))


def palette_mini():
    return (f'<div style="border:1px solid var(--bd);border-radius:0;overflow:hidden"><div class="pali" style="height:40px;font-size:13px">{ic("search", 15)}<span style="color:var(--tx)">gud</span><span class="sp"></span><span class="kbd">esc</span></div>'
            f'<div style="padding:4px"><div class="pi on">{ic("video", 15)}<span>Gudang A</span><small>NVR Gedung A</small></div><div class="pi">{ic("server", 15)}<span>NVR Gudang Patrol</span><small class="da">Blocked</small></div></div></div>'
            f'<div class="row g6 wrap"><span class="kbd">⌘K</span><span class="kbd">1 4 9 6</span><span class="kbd">Space</span><span class="kbd">Esc</span><span class="kbd">W</span><span class="kbd">I / O</span><span class="kbd">?</span></div>')


f00()
f01()


# ── writers ──────────────────────────────────────────────────────────────────────────────────
ORDER = {k: i for i, (k, _, _) in enumerate(PAGES)}
FRAMES.sort(key=lambda f: (ORDER[f["page"]], f["title"]))


def prune_css(html):
    used = set()
    for m in re.finditer(r'class="([^"]*)"', html):
        used.update(m.group(1).split())
    keep = []
    for rule in re.findall(r"[^{}]+\{[^{}]*\}", CSS):
        sel, decl = rule.split("{", 1)
        sels = []
        for one in sel.split(","):
            one = one.strip()
            if not one or one.startswith(("body", ".pgh", ".cap")):
                continue
            if all(c in used for c in re.findall(r"\.([A-Za-z][\w-]*)", one)):
                sels.append(one)
        if sels:
            keep.append(",".join(sels) + "{" + decl.strip())
    return "\n".join(keep)


def doc(title, css, body):
    return (f'<!doctype html>\n<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=1440">'
            f'<title>{title}</title><style>{css}</style></head><body>{body}</body></html>\n')


def check_output(text, where):
    for bad in ("ht" + "tp", "100" + "vh", "100" + "dvh", "<link", "@import", "url("):
        assert bad not in text, f"{where} contains {bad!r}"
    assert not re.search(r'<img\b(?![^>]*\bsrc="data:image/)', text), f"{where} contains non-data <img>"


def write_all():
    assert len(FRAMES) == 41, len(FRAMES)
    for k, _, _ in PAGES:
        n = sum(f["page"] == k for f in FRAMES)
        assert 1 <= n <= 12, (k, n)
    if LITE:
        out = ROOT / "import"
        out.mkdir(exist_ok=True)
        for old in list(out.glob("*.html")) + list(out.glob("manifest.json")):
            old.unlink()
        manifest = []
        for row, (k, name, desc) in enumerate(PAGES):
            fr = [f for f in FRAMES if f["page"] == k]
            body = "".join(f["html"] for f in fr)
            css = prune_css(body) + "\nbody{margin:0;padding:0;display:flex;flex-direction:column;gap:80px;align-items:flex-start;background:#070606}"
            text = doc(name, css, body)
            check_output(text, f"import/{k}.html")
            (out / f"{k}.html").write_text(text)
            manifest.append({
                "key": k,
                "section": name,
                "desc": desc,
                "persona": SECTION_PERSONAS[k],
                "row": row,
                "y": row * 1560,
                "file": f"{k}.html",
                "frames": [f["title"] for f in fr],
                "frameDetails": [{"title": f["title"], "cap": f["cap"]} for f in fr],
            })
        batches = [("B1", FRAMES[:14]), ("B2", FRAMES[14:28]), ("B3", FRAMES[28:])]
        for bname, bfr in batches:
            bbody = "".join(f["html"] for f in bfr)
            bcss = prune_css(bbody) + "\nbody{margin:0;padding:0;display:flex;flex-direction:column;gap:80px;align-items:flex-start;background:#070606}"
            btext = doc(bname, bcss, bbody)
            check_output(btext, f"import/{bname}.html")
            (out / f"{bname}.html").write_text(btext)
        (out / "manifest.json").write_text(json.dumps({
            "frameSize": [1440, 900],
            "singlePage": True,
            "targetPage": "Unified VMS · Product Design & Interactive Prototype",
            "batches": [{"file": f"{bn}.html", "frames": [f["title"] for f in bfr]} for bn, bfr in batches],
            "sections": manifest,
        }, ensure_ascii=False, indent=2) + "\n")
        print(f"import/: {len(PAGES)} sections + 3 batches (B1..B3) + manifest.json · {len(FRAMES)} frames")
        return
    fdir = ROOT / "frames"
    fdir.mkdir(exist_ok=True)
    for old in fdir.glob("*.html"):
        old.unlink()
    parts = []
    for k, name, desc in PAGES:
        parts.append(f'<div class="pgh">{name}<small>{desc}</small></div>')
        for f in FRAMES:
            if f["page"] == k:
                parts.append(f'<div><div class="cap">{esc(f["title"])}<small>{f["cap"]}</small></div>{f["html"]}</div>')
    text = doc("Unified VMS · UI overhaul kit", CSS, "".join(parts))
    check_output(text, "mockups.html")
    (ROOT / "mockups.html").write_text(text)
    one = CSS + "\nbody{padding:0;gap:0}"
    for i, f in enumerate(FRAMES, 1):
        t = doc(f["title"], one, f["html"])
        check_output(t, f"frames/{i:02d}.html")
        (fdir / f"{i:02d}.html").write_text(t)
    print(f"mockups.html + frames/01..{len(FRAMES):02d}.html · {len(PAGES)} pages")


if __name__ == "__main__":
    PAIRS = contrast_pairs()
    assert all(r >= 4.5 for *_, r in PAIRS), [p for p in PAIRS if p[3] < 4.5]
    if "--contrast" in sys.argv:
        groups = {}
        for th, fg, on, r in PAIRS:
            groups.setdefault((th, fg), []).append((r, on))
        for (th, fg), v in groups.items():
            lo, hi = min(v), max(v)
            print(f"{th:6} {fg:26} min {lo[0]:5.2f} on {lo[1]:22} max {hi[0]:5.2f}")
        print(f"{len(PAIRS)} pairs · 0 below 4.5:1")
    else:
        write_all()
