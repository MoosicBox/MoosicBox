# Inter 4.1 (bundled default face)

Licensed under the SIL Open Font License 1.1 (`OFL.txt`). Inter declares no
Reserved Font Name, so the subset below keeps the family name.

Source: the static TTFs in `extras/ttf/` of the nixpkgs `inter` 4.1 source
(`nix build nixpkgs#inter.src`). Only the regular weights 300, 400, 500, 600
and 700 are bundled; the document model has no italic.

Each face is subset with fontTools to keep the crate small (about 190 KB each).
It keeps Latin, Latin Extended, Greek, Cyrillic, punctuation, currency, arrows,
math and common symbols, plus the default layout features. Hinting is dropped
because egui does not use it:

```sh
nix shell nixpkgs#python3Packages.fonttools --command \
  pyftsubset Inter-Regular.ttf --output-file=Inter-Regular.ttf \
    --unicodes='U+0000-036F,U+0370-03FF,U+0400-052F,U+1E00-1EFF,U+2000-206F,U+2070-209F,U+20A0-20CF,U+2100-218F,U+2190-21FF,U+2200-22FF,U+2300-23FF,U+25A0-25FF,U+2600-26FF,U+2700-27BF,U+FB00-FB06,U+FEFF,U+FFFD' \
    --layout-features='kern,liga,calt,ccmp,locl,mark,mkmk,case,tnum' \
    --name-IDs='*' --name-languages='*' --notdef-outline --no-hinting
```
