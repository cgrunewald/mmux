# mmux marketing site

Static, standalone HTML, CSS and JavaScript in [public](public). Serve locally with `python3 -m http.server 48511 --bind 127.0.0.1 --directory site/public` from the repository root. The deployment contains only the web distribution. There are no analytics, app credentials or live connections to a fleet.

## Cloudflare Pages

1. Run `python3 site/tools/package.py` from the repository root with Python 3.10+. The resulting `dist/mmux-cloudflare-pages.zip` contains `index.html` at the root. No Node installation, Git integration, environment variables or server runtime is required for deployment.
2. In [Workers & Pages](https://dash.cloudflare.com/), choose **Create application → Pages → Direct Upload**. Select the drag-and-drop option and upload the ZIP. Use **Create a new deployment** for an existing direct-upload project. The [Cloudflare guide](https://developers.cloudflare.com/pages/get-started/direct-upload/) covers both methods. For Wrangler, upload the unzipped directory with `wrangler pages deploy site/public`.
3. Verify the four film players, the missing-page response and the release links on your domain. The page can be public while GitHub releases remain private. This package does not proxy GitHub, expose a token or contain installers. Public binary distribution would require a separately authorized download location.

To check the archive locally, extract it into an empty directory, then run `wrangler pages dev <directory> --port 48511`. CSS, JavaScript, font files, images, MP4s and caption tracks are served from the same origin. The included `_headers` declares a content security policy and short media cache lifetime. No third-party widgets or analytics are required.

## Maintenance

- **Visual system.** The app icon sets the palette for the landscape and all four films. A blue glow marks the left pane, amber the upper right and green the lower right. Geist provides the main typography and Geist Mono the machine labels. Self-hosted font licenses are included. The three-pane mark uses the arrangement and color accents of the app icon. The network illustration is interactive and clearly labeled as a simulation.
- **Art.** To regenerate the desktop, tablet and phone backgrounds, install `@napi-rs/canvas@1.2.1` into a separate tools directory and set `NODE_PATH` to its node_modules folder. Run `node site/tools/horizon.cjs` once for each argument, `desktop`, `tablet` and `mobile`. The generator is deterministic.
- **Media.** Skin images are native 2× captures. App images and film posters come from the [Splice production](../docs/videos/release-clips/README.md). MP4s are web copies of the four exports, with fast-start metadata and VTT captions. The masters stay in Movies. No film is fetched until someone plays it.
- **Tests.** With [example test dependencies](../examples/tests/README.md) installed and the static server running, use `node site/tools/check.mjs` from the root. Set `SITE_URL` to change the origin. Chrome checks five sizes and plays all four videos. Screenshots go to `target/site-checks`.
- **Distribution.** The GitHub downloads require repository access. Version 0.6.1 is a signed, unnotarized pre-release. When updating versions, update both the download text and link and the assertion in the browser check. Review access and licensing before public distribution.
