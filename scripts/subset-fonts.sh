#!/usr/bin/env bash
# Regenerates the fonts built into Varco from assets/fonts/source (needs pyftsubset, python3).
# Only the characters the window writes itself: names typed elsewhere fall back to egui's fonts.
set -euo pipefail
cd "$(dirname "$0")/.."

fonts=assets/fonts
# Basic Latin, Latin-1 Supplement, Latin Extended-A, General Punctuation, Arrows.
ranges="U+0020-007E,U+00A0-017F,U+2000-206F,U+2190-21FF"
text=$(mktemp)
trap 'rm -f "$text"' EXIT
# Whatever else the texts of the window hold.
find src -name '*.rs' -exec cat {} + >"$text"

for name in FiraSans-Book FiraSans-Medium FiraSansCondensed-Medium; do
  # The trademark notice (name 7) is about the Fira name, which the subset no longer carries.
  pyftsubset "$fonts/source/$name.ttf" --output-file="$fonts/${name/Fira/Varco}.ttf" \
    --unicodes="$ranges" --text-file="$text" --name-IDs=0,1,2,3,4,5,6,8,9,11,12,13,14,16,17
done

# A subset is a Modified Version under the OFL, and "Fira" is a Reserved Font Name.
python3 - "$fonts"/VarcoSans*.ttf <<'PY'
import sys
from fontTools.ttLib import TTFont
for path in sys.argv[1:]:
    font = TTFont(path, recalcTimestamp=False)
    for record in font["name"].names:
        if record.nameID in (1, 3, 4, 6, 16):
            name = record.toUnicode()
            record.string = name.replace("Fira Sans", "Varco Sans").replace("FiraSans", "VarcoSans")
    font.save(path)
PY
ls -l "$fonts"/VarcoSans*.ttf
