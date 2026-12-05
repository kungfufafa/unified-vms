"""Regenerate the app icons in packaging/icons from packaging/icons/unified-vms-1024.png.

Requires Pillow (`pip install pillow`). Outputs: the Windows .ico (embedded by
apps/desktop/build.rs), the macOS .icns (Apple's 824 px safe area on a 1024 px canvas)
and the 512 px Linux PNG.
"""

from pathlib import Path

from PIL import Image

ICONS = Path(__file__).resolve().parent.parent / "packaging" / "icons"


def main():
    master = Image.open(ICONS / "unified-vms-1024.png").convert("RGBA")
    master.save(ICONS / "unified-vms.ico", sizes=[(s, s) for s in (16, 20, 24, 32, 40, 48, 64, 128, 256)])
    master.resize((512, 512), Image.LANCZOS).save(ICONS / "unified-vms.png")
    mac = Image.new("RGBA", (1024, 1024), (0, 0, 0, 0))
    mac.alpha_composite(master.resize((824, 824), Image.LANCZOS), (100, 100))
    mac.save(ICONS / "unified-vms.icns")


if __name__ == "__main__":
    main()
