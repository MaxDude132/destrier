#!/bin/sh
# Writes runtime/fonts/DejaVuSans-subset.ttf, the graphics module's default
# font: DejaVu Sans cut down to Latin, Greek, Cyrillic and common
# punctuation, its kerning kept as a `kern` table (which stb_truetype reads).
# Needs fonttools (`pip install fonttools`) and DejaVu Sans (Debian and
# Ubuntu: fonts-dejavu-core); give another path to the font as $1.
set -e
font=${1:-/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf}
cd "$(dirname "$0")/.."
pyftsubset "$font" \
    --unicodes="U+0020-007E,U+00A0-017F,U+0370-03FF,U+0400-045F,U+2010-2027,U+2030-203A,U+20AC,U+2122,U+2190-2193,U+2212" \
    --layout-features=kern --legacy-kern --no-hinting \
    --drop-tables+=GSUB,GPOS,FFTM,MATH,GDEF \
    --output-file=runtime/fonts/DejaVuSans-subset.ttf
