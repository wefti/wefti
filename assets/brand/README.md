# Wefti brand kit

The mark shows a weaver bird in a hanging nest. The bird and the top leaf share an accent color.
Use the lowercase wordmark in graphics. Write **Wefti** in text and `wefti` in commands.

## Choose an asset

| File | Size in pixels | Use |
| --- | --- | --- |
| `wefti-mark-light.svg`, `wefti-mark-dark.svg` | 128 × 128 | Use the variant that matches the background. |
| `wefti-mark.svg` | 128 × 128 | Let the browser select the variant. |
| `wefti-wordmark-light.svg`, `wefti-wordmark-dark.svg` | 250 × 88 | Show the bird and the product name together. |
| `wefti-mark-128.png`, `wefti-mark-256.png`, `wefti-mark-512.png` | 128, 256, 512 square | Use the mark with a transparent background. |
| `wefti-avatar-512.png` | 512 × 512 | Use the square graphite tile for the organization avatar. |
| `favicon.svg`, `favicon-32x32.png` | 128, 32 square | Use the adaptive browser icon with a raster fallback. |
| `apple-touch-icon.png`, `icon-192.png`, `icon-512.png` | 180, 192, 512 square | Use the graphite tile for home screens. |
| `og-card.svg`, `og-card.png` | 1200 × 630 | Use the PNG for link previews. |
| `social-preview.svg`, `social-preview.png` | 1280 × 640 | Use the PNG for the GitHub repository preview. |

Keep the proportions of the mark. Leave space around the twig and the nest.
Keep release numbers and benchmark results on the release and report pages.

## Colors

| Use | Light theme | Dark theme |
| --- | --- | --- |
| Background | `#faf9f6` | `#151516` |
| Text | `#1c1c1b` | `#faf9f7` |
| Secondary text | `#444443` | `#d2d1cd` |
| Bird and leaf | `#cf4d0c` | `#ff8246` |
| Links | `#b33400` | `#ff8246` |
| Selected control with white text | `#bd4000` | `#bd4000` |

## Regenerate the assets

The first path in `wefti-mark-light.svg` defines the mark. The terminal artwork generator uses the same 21 subpaths.
Keep their order when you edit the mark.

Install Node.js and `rsvg-convert` from librsvg. Use Helvetica Neue and Menlo for the reference raster images.
Run this command from the repository root.

```sh
node assets/brand/render.mjs
```

The script rebuilds the SVG and PNG files. It copies the web assets to `site/assets/`.
Check the text width on both social cards if the system uses different fonts.

## License

The files in this directory use `MIT OR Apache-2.0`. See `LICENSE-MIT` and `LICENSE-APACHE` at the repository root.
