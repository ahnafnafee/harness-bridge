# harness-bridge media kit

[![Switch tools. Keep your place.](../.github/assets/social-preview.png)](../.github/assets/social-preview.png)

[Landscape demo](../.github/assets/bridge-demo.mp4) · [Vertical teaser](../.github/assets/bridge-story.mp4) · [Trailer poster](../.github/assets/trailer-poster.webp) · [Animated preview](../.github/assets/bridge-preview.webp) · [App icon](../assets/icon.png)

## Social cards

<a href="../.github/assets/sessions.png"><img src="../.github/assets/sessions.png" width="46%" alt="Find a saved coding session in the workbench"></a>
<a href="../.github/assets/preview.png"><img src="../.github/assets/preview.png" width="46%" alt="Preview the transfer before writing to the destination"></a>

The cards are 1080 × 1350 PNGs. The landscape link preview is 1280 × 640. Select an image to open it at full resolution.

## Screenshots

[Session workbench](../.github/assets/workbench.png) · [Transfer preview](../.github/assets/transfer.png)

If you replace either screenshot, use sample sessions and check the visible paths, messages and titles for personal information before rendering.

## Rebuild the assets

Install Node.js and FFmpeg, then run these commands from the repository root.

```sh
cd promo
npm ci
npm run stills
npm run film
```

The renderers write to `.github/assets/`. Keep both source screenshots there when rebuilding the cards and video.
