# Regenerates Inter-Regular.ttf / Inter-SemiBold.ttf from the Google Fonts variable
# file (https://github.com/google/fonts/tree/main/ofl/inter, SIL OFL 1.1):
#   python3 -I inter_instance.py "Inter[opsz,wght].ttf" .
# Static instances (egui draws one instance of a variable font), tabular digits
# by default, private-use code points removed (Phosphor icons live there).
import sys
from fontTools.ttLib import TTFont
from fontTools.varLib.instancer import instantiateVariableFont
from fontTools import subset
src, out_dir = sys.argv[1], sys.argv[2]
for wght, name in [(400, "Regular"), (600, "SemiBold")]:
    f = TTFont(src)
    inst = instantiateVariableFont(f, {"wght": wght, "opsz": 14}, updateFontNames=True)
    # Tabular digits by default (egui can't turn on OpenType features): map 0-9
    # to the glyphs the 'tnum' feature would pick, so live numbers don't jitter.
    gsub = inst["GSUB"].table
    tnum = {}
    for fr in gsub.FeatureList.FeatureRecord:
        if fr.FeatureTag == "tnum":
            for li in fr.Feature.LookupListIndex:
                for st in gsub.LookupList.Lookup[li].SubTable:
                    tnum.update(getattr(st, "mapping", {}) or {})
    for t in inst["cmap"].tables:
        for d in "0123456789":
            g = t.cmap.get(ord(d))
            if g in tnum:
                t.cmap[ord(d)] = tnum[g]
    # Drop private-use code points (U+E000-F8FF): icon fonts live there.
    cmap = inst.getBestCmap()
    keep = [u for u in cmap if not (0xE000 <= u <= 0xF8FF or 0xF0000 <= u)]
    opts = subset.Options()
    opts.layout_features = ["*"]
    opts.name_IDs = ["*"]
    opts.name_languages = ["*"]
    opts.notdef_outline = True
    sub = subset.Subsetter(opts)
    sub.populate(unicodes=keep)
    sub.subset(inst)
    inst.save(f"{out_dir}/Inter-{name}.ttf")
    widths = {d: inst["hmtx"][inst.getBestCmap()[ord(d)]][0] for d in "0123456789"}
    print(name, "digit widths:", set(widths.values()))
