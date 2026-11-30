# MSIX assets

`scripts/make-msix.ps1` puts these into the package's `Assets\` folder. A
file of the same name in `packaging/msix/Assets/` (designed artwork) is
used as it is; otherwise it is scaled from
`crates/pdfrust-app/assets/icon-256.png` (centred, transparent padding).

| File | Size (px) | Used for |
|---|---|---|
| `StoreLogo.png` | 50 x 50 | package logo (installer, Settings > Apps) |
| `Square44x44Logo.png` | 44 x 44 | taskbar, Start list, title bar |
| `Square150x150Logo.png` | 150 x 150 | medium Start tile |
| `Wide310x150Logo.png` | 310 x 150 | wide tile |
| `SmallTile.png` | 71 x 71 | small tile |
| `LargeTile.png` | 310 x 310 | large tile |
| `FileIcon.png` | 44 x 44 | `.pdf` files associated with the package |

For crisp results at every display scale, designed assets can add the
qualified variants MRT picks automatically, e.g. `Square44x44Logo.scale-200.png`
(88 x 88) and `Square44x44Logo.targetsize-24_altform-unplated.png`; then
add a `makepri` step (`makepri new /pr <stage> /cf priconfig.xml`) before
`makeappx pack`.
