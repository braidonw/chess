# Piece sprites

These piece images are the **Cburnett** set by Colin M.L. Burnett — the same
Staunton-style set lichess uses by default.

- **Source:** the lichess (lila) repository,
  `public/piece/cburnett/{wP,wN,wB,wR,wQ,wK,bP,bN,bB,bR,bQ,bK}.svg`
  <https://github.com/lichess-org/lila/tree/master/public/piece/cburnett>
- **Original:** Wikimedia Commons "Standard chess diagram" SVG pieces.
- **License:** multi-licensed GFDL / BSD / GPLv2+. Free to use and redistribute
  with attribution.

## Regenerating the PNGs

The `.png` files here were rasterized from the source SVGs at 160×160 with
[librsvg](https://gitlab.gnome.org/GNOME/librsvg):

```sh
# from a directory of the 12 cburnett SVGs
for f in wP wN wB wR wQ wK bP bN bB bR bQ bK; do
  rsvg-convert -w 160 -h 160 "$f.svg" -o "$f.png"
done
```

To change piece style, drop in a different set's SVGs (e.g. merida, alpha,
staunty from the same lichess repo) and re-run the command — the filenames are
the same across sets.
