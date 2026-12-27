#!/usr/bin/env python3
"""Download official IBM Plex and Source Han Sans SC releases, subset, and merge
into compact CFF/OTF fonts bundled with Taggy.

Outputs:
  assets/fonts/TaggySans-Regular.otf   (IBM Plex Sans Regular + Source Han Sans SC Regular)
  assets/fonts/TaggySans-Medium.otf    (IBM Plex Sans Medium + Source Han Sans SC Medium)
  assets/fonts/IBMPlexMono-Regular.otf (IBM Plex Mono Regular Latin/UI subset)
  assets/fonts/OFL-IBM-Plex.txt
  assets/fonts/OFL-Source-Han-Sans.txt

Usage:
  uv run --with fonttools --with cffsubr scripts/build_fonts.py
"""

from __future__ import annotations

import pathlib
import tempfile
import urllib.request
import zipfile
from io import BytesIO

import cffsubr
from fontTools import subset
from fontTools.misc.psCharStrings import T2CharString
from fontTools.ttLib import TTFont, newTable
from fontTools.ttLib.tables._c_m_a_p import CmapSubtable

ROOT = pathlib.Path(__file__).resolve().parent.parent
OUT_DIR = ROOT / "assets" / "fonts"
SRC_DIR = ROOT / "crates" / "taggy-app" / "src"

IBM_PLEX_SANS_URL = (
    "https://github.com/IBM/plex/releases/download/"
    "%40ibm/plex-sans%401.3.6/ibm-plex-sans.zip"
)
IBM_PLEX_MONO_URL = (
    "https://github.com/IBM/plex/releases/download/"
    "%40ibm/plex-mono%402.5.0/ibm-plex-mono.zip"
)
SOURCE_HAN_SANS_SC_URL = (
    "https://github.com/adobe-fonts/source-han-sans/releases/download/"
    "2.005R/09_SourceHanSansSC.zip"
)

LATIN_RANGES = [
    (0x0020, 0x007E),  # Basic Latin
    (0x00A0, 0x00FF),  # Latin-1 Supplement
    (0x0100, 0x017F),  # Latin Extended-A
    (0x2000, 0x206F),  # General Punctuation
    (0x20A0, 0x20CF),  # Currency Symbols
    (0x2100, 0x23FF),  # Letterlike, Number Forms, Arrows, Math, Misc Technical
    (0x25A0, 0x27BF),  # Geometric Shapes, Misc Symbols, Dingbats
]

CJK_PUNCT_RANGES = [
    (0x3000, 0x303F),  # CJK Symbols and Punctuation
    (0xFF00, 0xFFEF),  # Halfwidth and Fullwidth Forms
]


def download_bytes(url: str, label: str, cache_name: str) -> bytes:
    cache_dir = pathlib.Path(tempfile.gettempdir()) / "taggy-font-cache"
    cache_dir.mkdir(parents=True, exist_ok=True)
    cache_path = cache_dir / cache_name
    if cache_path.exists() and cache_path.stat().st_size > 0:
        data = cache_path.read_bytes()
        print(f"Using cached {label}: {len(data) / (1024 * 1024):.2f} MiB")
        return data
    print(f"Downloading {label} from {url} ...")
    req = urllib.request.Request(url, headers={"User-Agent": "taggy-font-build/1.0"})
    with urllib.request.urlopen(req, timeout=180) as resp:
        data = resp.read()
    cache_path.write_bytes(data)
    print(f"  -> {len(data) / (1024 * 1024):.2f} MiB")
    return data


def find_zip_entry(zf: zipfile.ZipFile, filename: str) -> str:
    lower = filename.lower()
    matches = [n for n in zf.namelist() if pathlib.PurePosixPath(n).name.lower() == lower]
    if not matches:
        raise FileNotFoundError(f"{filename} not found in archive")
    # Prefer non-variable static OTF paths when duplicates exist
    matches.sort(key=lambda n: ("static" not in n.lower(), "otf" not in n.lower(), len(n)))
    return matches[0]


def collect_app_chars() -> set[int]:
    chars: set[int] = set()
    for path in SRC_DIR.rglob("*.rs"):
        text = path.read_text(encoding="utf-8")
        for ch in text:
            cp = ord(ch)
            if cp >= 0x20:
                chars.add(cp)
    return chars


def range_set(ranges: list[tuple[int, int]]) -> set[int]:
    out: set[int] = set()
    for lo, hi in ranges:
        out.update(range(lo, hi + 1))
    return out


def gb2312_chars() -> set[int]:
    chars: set[int] = set()
    for b1 in range(0xB0, 0xF8):
        for b2 in range(0xA1, 0xFF):
            try:
                ch = bytes([b1, b2]).decode("gb2312")
            except UnicodeDecodeError:
                continue
            if len(ch) == 1:
                chars.add(ord(ch))
    return chars


def subset_font(
    src_path: pathlib.Path,
    unicodes: set[int],
    layout_features: list[str],
    desubroutinize: bool = True,
) -> TTFont:
    font = TTFont(str(src_path))
    options = subset.Options()
    options.desubroutinize = desubroutinize
    options.notdef_outline = True
    options.layout_features = layout_features
    options.layout_closure = bool(layout_features)
    options.name_IDs = ["*"]
    options.name_legacy = True
    options.name_languages = ["*"]
    subsetter = subset.Subsetter(options=options)
    subsetter.populate(unicodes=sorted(unicodes))
    subsetter.subset(font)
    return font


def has_width_operand(program: list) -> bool:
    """Return True if a T2 charstring program begins with an optional width operand."""
    # Operations that take an even count of operands before optional width:
    even_ops = {
        "hstem",
        "vstem",
        "hstemhm",
        "vstemhm",
        "rmoveto",
        "endchar",
        "hintmask",
        "cntrmask",
    }
    odd_ops = {"hmoveto", "vmoveto"}
    num_count = 0
    for item in program:
        if isinstance(item, str):
            if item in even_ops:
                return (num_count % 2) == 1
            if item in odd_ops:
                return (num_count % 2) == 0
            return False
        num_count += 1
    return False


def reencode_cff_width(
    program: list,
    orig_default: float,
    orig_nominal: float,
    target_default: float,
    target_nominal: float,
) -> list:
    """Rewrite leading CFF width operand from source Private dict to target Private dict."""
    prog = list(program)
    if has_width_operand(prog):
        true_width = orig_nominal + prog[0]
        prog = prog[1:]
    else:
        true_width = orig_default

    if true_width != target_default:
        delta = true_width - target_nominal
        if isinstance(delta, float) and delta.is_integer():
            delta = int(delta)
        prog.insert(0, delta)
    return prog


def set_name_records(font: TTFont, family: str, subfamily: str, ps_name: str) -> None:
    full_name = f"{family} {subfamily}" if subfamily != "Regular" else f"{family} Regular"
    name_table = font["name"]
    entries = {
        0: "Copyright IBM Corp. (IBM Plex) & Adobe (Source Han Sans). Licensed under SIL OFL 1.1.",
        1: family,
        2: subfamily,
        3: f"1.000;TGGY;{ps_name}",
        4: full_name,
        5: "Version 1.000",
        6: ps_name,
        16: family,
        17: subfamily,
    }
    for name_id, value in entries.items():
        name_table.setName(value, name_id, 3, 1, 0x0409)  # Windows Unicode BMP en-US
        name_table.setName(value, name_id, 1, 0, 0)  # Mac Roman English


def update_cmap(font: TTFont, new_mappings: dict[int, str]) -> None:
    cmap = font["cmap"]
    for table in cmap.tables:
        if table.isUnicode():
            if table.format == 4:
                for cp, gname in new_mappings.items():
                    if cp <= 0xFFFF:
                        table.cmap[cp] = gname
            elif table.format == 12:
                for cp, gname in new_mappings.items():
                    table.cmap[cp] = gname

    if any(cp > 0xFFFF for cp in new_mappings):
        has_fmt12 = any(t.isUnicode() and t.format == 12 for t in cmap.tables)
        if not has_fmt12:
            base_cmap = dict(font.getBestCmap())
            base_cmap.update(new_mappings)
            sub12 = CmapSubtable.newSubtable(12)
            sub12.platformID = 3
            sub12.platEncID = 10
            sub12.language = 0
            sub12.cmap = base_cmap
            cmap.tables.append(sub12)


def merge_latin_and_cjk(
    latin_path: pathlib.Path,
    cjk_path: pathlib.Path,
    out_path: pathlib.Path,
    subfamily: str,
    weight_class: int,
    app_chars: set[int],
) -> None:
    latin_unicodes = range_set(LATIN_RANGES) | {
        cp for cp in app_chars if cp < 0x2E80 or (0x2000 <= cp <= 0x27BF)
    }
    latin = subset_font(
        latin_path,
        latin_unicodes,
        layout_features=["kern", "liga", "tnum", "ccmp", "locl"],
        desubroutinize=True,
    )
    latin_cmap = dict(latin.getBestCmap())

    cjk_unicodes = (
        gb2312_chars()
        | range_set(CJK_PUNCT_RANGES)
        | app_chars
    )
    cjk_unicodes -= set(latin_cmap.keys())
    cjk = subset_font(
        cjk_path,
        cjk_unicodes,
        layout_features=[],
        desubroutinize=True,
    )

    if latin["head"].unitsPerEm != cjk["head"].unitsPerEm:
        raise ValueError(
            f"UPM mismatch: latin={latin['head'].unitsPerEm} cjk={cjk['head'].unitsPerEm}"
        )

    latin_cff = latin["CFF "].cff.topDictIndex[0]
    cjk_cff = cjk["CFF "].cff.topDictIndex[0]
    latin_private = latin_cff.Private
    target_default = getattr(latin_private, "defaultWidthX", 0)
    target_nominal = getattr(latin_private, "nominalWidthX", 0)

    is_cid = hasattr(cjk_cff, "FDArray")
    cjk_cmap = cjk.getBestCmap()
    cjk_hmtx = cjk["hmtx"].metrics
    latin_hmtx = latin["hmtx"].metrics
    latin_glyph_order = list(latin.getGlyphOrder())
    latin_charstrings = latin_cff.CharStrings
    existing_cs = [latin_charstrings[name] for name in latin_glyph_order]
    added_cs: list[T2CharString] = []
    latin_charset = list(latin_cff.charset)

    new_cmap: dict[int, str] = {}
    orig_to_new: dict[str, str] = {}

    for cp in sorted(cjk_cmap):
        orig_name = cjk_cmap[cp]
        if orig_name == ".notdef" or cp in latin_cmap:
            continue
        if orig_name in orig_to_new:
            new_cmap[cp] = orig_to_new[orig_name]
            continue

        new_name = f"cjk_u{cp:04X}"
        orig_cs = cjk_cff.CharStrings[orig_name]
        if is_cid:
            orig_gid = cjk_cff.CharStrings.charStrings[orig_name]
            fd_idx = cjk_cff.FDSelect[orig_gid]
            orig_private = cjk_cff.FDArray[fd_idx].Private
        else:
            orig_private = cjk_cff.Private

        orig_default = getattr(orig_private, "defaultWidthX", 0)
        orig_nominal = getattr(orig_private, "nominalWidthX", 0)

        orig_cs.decompile()
        new_program = reencode_cff_width(
            orig_cs.program,
            orig_default,
            orig_nominal,
            target_default,
            target_nominal,
        )
        new_cs = T2CharString(program=new_program, private=latin_private, globalSubrs=[])
        new_cs.compile()

        latin_glyph_order.append(new_name)
        latin_charset.append(new_name)
        added_cs.append(new_cs)
        latin_hmtx[new_name] = cjk_hmtx[orig_name]
        orig_to_new[orig_name] = new_name
        new_cmap[cp] = new_name

    # Sync CFF structures
    latin_cff.charset = latin_charset
    latin_cff.CharStrings.charStrings = {
        name: gid for gid, name in enumerate(latin_glyph_order)
    }
    latin_cff.CharStrings.charStringsIndex.items = existing_cs + added_cs
    latin_cff.CharStrings.charStringsIndex.offsets = None
    latin_cff.CharStrings.charStringsIndex.file = None
    # Refresh raw glyph order & maxp
    latin.setGlyphOrder(latin_glyph_order)
    latin["maxp"].numGlyphs = len(latin_glyph_order)
    update_cmap(latin, new_cmap)

    # Format 3.0 post table is standard and compact for CFF/OTF
    post = newTable("post")
    post.formatType = 3.0
    post.italicAngle = 0.0
    post.underlinePosition = latin["post"].underlinePosition
    post.underlineThickness = latin["post"].underlineThickness
    post.isFixedPitch = 0
    post.minMemType42 = 0
    post.maxMemType42 = 0
    post.minMemType1 = 0
    post.maxMemType1 = 0
    latin["post"] = post

    # Harmonize vertical metrics for balanced Latin + CJK line height
    latin["hhea"].ascent = 1025
    latin["hhea"].descent = -275
    latin["hhea"].lineGap = 0
    os2 = latin["OS/2"]
    os2.sTypoAscender = 860
    os2.sTypoDescender = -140
    os2.sTypoLineGap = 0
    os2.usWinAscent = 1025
    os2.usWinDescent = 275
    os2.fsSelection |= 1 << 7  # USE_TYPO_METRICS
    os2.usWeightClass = weight_class

    ps_name = f"TaggySans-{subfamily}"
    set_name_records(latin, "Taggy Sans", subfamily, ps_name)
    latin["CFF "].cff.fontNames = [ps_name]
    latin_cff.FullName = f"Taggy Sans {subfamily}"
    latin_cff.FamilyName = "Taggy Sans"
    latin_cff.Weight = subfamily

    # Ensure CFF subrs are clean before subroutinizing
    if hasattr(latin_cff.Private, "Subrs"):
        del latin_cff.Private.Subrs
    gsubrs = latin["CFF "].cff.GlobalSubrs
    gsubrs.items = []
    gsubrs.offsets = None
    gsubrs.file = None

    print(
        f"Merged {ps_name}: {len(latin_cmap)} Latin + {len(new_cmap)} CJK "
        f"= {len(latin_glyph_order)} glyphs"
    )
    cffsubr.subroutinize(latin)
    latin.save(str(out_path))
    print(f"  -> Saved {out_path.name}: {out_path.stat().st_size / (1024 * 1024):.2f} MiB")


def build_mono(mono_path: pathlib.Path, out_path: pathlib.Path, app_chars: set[int]) -> None:
    mono_unicodes = range_set(LATIN_RANGES) | {
        cp for cp in app_chars if cp < 0x2E80 or (0x2000 <= cp <= 0x27BF)
    }
    mono = subset_font(
        mono_path,
        mono_unicodes,
        layout_features=["kern", "liga", "tnum", "ccmp", "locl"],
        desubroutinize=True,
    )
    cffsubr.subroutinize(mono)
    mono.save(str(out_path))
    print(
        f"  -> Saved {out_path.name}: {out_path.stat().st_size / 1024:.1f} KiB "
        f"({len(mono.getBestCmap())} chars)"
    )


def main() -> None:
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    app_chars = collect_app_chars()
    print(f"Collected {len(app_chars)} unique characters from {SRC_DIR}")

    with tempfile.TemporaryDirectory(prefix="taggy-fonts-") as tmp:
        tmp_path = pathlib.Path(tmp)

        sans_zip_bytes = download_bytes(
            IBM_PLEX_SANS_URL, "IBM Plex Sans 1.3.6", "ibm-plex-sans-1.3.6.zip"
        )
        mono_zip_bytes = download_bytes(
            IBM_PLEX_MONO_URL, "IBM Plex Mono 2.5.0", "ibm-plex-mono-2.5.0.zip"
        )
        cjk_zip_bytes = download_bytes(
            SOURCE_HAN_SANS_SC_URL, "Source Han Sans SC 2.005R", "source-han-sans-sc-2.005R.zip"
        )

        with zipfile.ZipFile(BytesIO(sans_zip_bytes)) as zf:
            for name in ("IBMPlexSans-Regular.otf", "IBMPlexSans-Medium.otf"):
                entry = find_zip_entry(zf, name)
                (tmp_path / name).write_bytes(zf.read(entry))
            lic_entry = find_zip_entry(zf, "LICENSE.txt")
            (OUT_DIR / "OFL-IBM-Plex.txt").write_bytes(zf.read(lic_entry))

        with zipfile.ZipFile(BytesIO(mono_zip_bytes)) as zf:
            entry = find_zip_entry(zf, "IBMPlexMono-Regular.otf")
            (tmp_path / "IBMPlexMono-Regular.otf").write_bytes(zf.read(entry))

        with zipfile.ZipFile(BytesIO(cjk_zip_bytes)) as zf:
            for name in ("SourceHanSansSC-Regular.otf", "SourceHanSansSC-Medium.otf"):
                entry = find_zip_entry(zf, name)
                (tmp_path / name).write_bytes(zf.read(entry))
            lic_entry = find_zip_entry(zf, "LICENSE.txt")
            (OUT_DIR / "OFL-Source-Han-Sans.txt").write_bytes(zf.read(lic_entry))

        merge_latin_and_cjk(
            tmp_path / "IBMPlexSans-Regular.otf",
            tmp_path / "SourceHanSansSC-Regular.otf",
            OUT_DIR / "TaggySans-Regular.otf",
            subfamily="Regular",
            weight_class=400,
            app_chars=app_chars,
        )
        merge_latin_and_cjk(
            tmp_path / "IBMPlexSans-Medium.otf",
            tmp_path / "SourceHanSansSC-Medium.otf",
            OUT_DIR / "TaggySans-Medium.otf",
            subfamily="Medium",
            weight_class=500,
            app_chars=app_chars,
        )
        build_mono(
            tmp_path / "IBMPlexMono-Regular.otf",
            OUT_DIR / "IBMPlexMono-Regular.otf",
            app_chars=app_chars,
        )

    total = sum(p.stat().st_size for p in OUT_DIR.glob("*.otf"))
    print(f"Total bundled OTF size: {total / (1024 * 1024):.2f} MiB")


if __name__ == "__main__":
    main()
