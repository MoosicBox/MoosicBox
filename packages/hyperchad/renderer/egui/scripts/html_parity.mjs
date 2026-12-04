// Measure element rectangles of the HTML (vanilla-js) app in headless Chromium.
//
// Usage: node html_parity.mjs <config.json> <output-directory>
// The config is {"base_url", "viewport": [w, h], "font": {"family", "size",
// "faces": [{"weight", "path"}]} and "scrollbar": width (optional), "pages": [{"name", "url",
// "reveal": [ids]}]}. For each page this writes <name>.png and returns, in
// <output-directory>/html.json, every element with an id and every anchor:
// its rectangle clipped like egui's (viewport and overflow-clipping ancestors) and whether it is visible.
//
// Playwright comes from the vanilla-js web package (pnpm install there); the
// browser is the Nix shell's Chromium unless PARITY_CHROMIUM names another.
import { createRequire } from 'node:module';
import { existsSync, readdirSync, readFileSync, writeFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));
const web = path.resolve(here, '../../vanilla_js/web');
const require = createRequire(path.join(web, 'package.json'));
const { chromium } = require('playwright');

function chromiumExecutable() {
    if (process.env.PARITY_CHROMIUM) return process.env.PARITY_CHROMIUM;
    const root = process.env.PLAYWRIGHT_BROWSERS_PATH;
    if (!root) return undefined;
    for (const entry of readdirSync(root).sort().reverse()) {
        if (!entry.startsWith('chromium-')) continue;
        const candidate = path.join(root, entry, 'chrome-linux64', 'chrome');
        if (existsSync(candidate)) return candidate;
    }
    return undefined;
}

const [configPath, outputDirectory] = process.argv.slice(2);
const config = JSON.parse(readFileSync(configPath, 'utf8'));
const [width, height] = config.viewport;

// The egui app paints with its bundled font at its own root size; the HTML
// app leaves both to the browser (16px serif). Give the page the same font
// and size so the rectangles are comparable.
function fontCss(font) {
    if (!font) return '';
    const faces = font.faces.map(
        ({ weight, path: file }) =>
            `@font-face { font-family: '${font.family}'; font-weight: ${weight}; ` +
            `src: url(data:font/ttf;base64,${readFileSync(file).toString('base64')}) format('truetype'); }`,
    );
    return `${faces.join('\n')}\nhtml { font-family: '${font.family}'; font-size: ${font.size}px; }\n`;
}
// egui reserves a scrollbar gutter in an overflowing scroll container; the
// browser does too once its scrollbars are shown, at this width.
function scrollbarCss(size) {
    return size == null
        ? ''
        : `::-webkit-scrollbar { width: ${size}px; height: ${size}px; }\n`;
}
const css = fontCss(config.font) + scrollbarCss(config.scrollbar);
const browser = await chromium.launch({
    executablePath: chromiumExecutable(),
    // Playwright hides scrollbars in headless mode, which takes their gutter
    // out of the layout.
    ignoreDefaultArgs:
        config.scrollbar == null ? [] : ['--hide-scrollbars'],
});
const results = {};
try {
    for (const page of config.pages) {
        const context = await browser.newContext({
            viewport: { width, height },
            deviceScaleFactor: 1,
        });
        const tab = await context.newPage();
        await tab.goto(new URL(page.url, config.base_url).toString(), {
            // The app keeps an SSE stream open, so the network never goes idle.
            waitUntil: 'load',
        });
        if (css !== '') {
            await tab.addStyleTag({ content: css });
            await tab.evaluate(() => document.fonts.ready);
        }
        // Let hx-trigger="load" fragments and fonts settle.
        await tab.waitForTimeout(2500);
        await tab.evaluate((ids) => {
            for (const id of ids) {
                const element = document.getElementById(id);
                if (element) {
                    element.style.visibility = 'visible';
                    // Keep an inline `display: flex`: clearing it would lay
                    // the element out as a block (a modal's centering).
                    if (element.style.display === 'none') {
                        element.style.display = '';
                    }
                }
            }
        }, page.reveal ?? []);
        await tab.waitForTimeout(300);
        await tab.screenshot({
            path: path.join(outputDirectory, `${page.name}.png`),
        });
        results[page.name] = await tab.evaluate(
            ([w, h]) => {
                // Like egui's, a rectangle is clipped by the viewport and by
                // every ancestor that clips its overflow (to that ancestor's
                // padding box, inside its scrollbar), up to a fixed element.
                const clip = (element) => {
                    const rect = element.getBoundingClientRect();
                    let [x0, y0, x1, y1] = [0, 0, w, h];
                    const fixed = (e) =>
                        getComputedStyle(e).position === 'fixed';
                    for (
                        let e = fixed(element) ? null : element.parentElement;
                        e && e !== document.documentElement;
                        e = fixed(e) ? null : e.parentElement
                    ) {
                        const style = getComputedStyle(e);
                        if (
                            style.overflowX === 'visible' &&
                            style.overflowY === 'visible'
                        ) {
                            continue;
                        }
                        const box = e.getBoundingClientRect();
                        const left = box.left + e.clientLeft;
                        const top = box.top + e.clientTop;
                        x0 = Math.max(x0, left);
                        y0 = Math.max(y0, top);
                        x1 = Math.min(x1, left + e.clientWidth);
                        y1 = Math.min(y1, top + e.clientHeight);
                    }
                    x0 = Math.max(x0, rect.left);
                    y0 = Math.max(y0, rect.top);
                    x1 = Math.min(x1, rect.right);
                    y1 = Math.min(y1, rect.bottom);
                    return x1 > x0 && y1 > y0
                        ? [x0, y0, x1 - x0, y1 - y0]
                        : null;
                };
                const visible = (element) => {
                    for (let e = element; e; e = e.parentElement) {
                        const style = getComputedStyle(e);
                        if (style.display === 'none') return false;
                    }
                    return getComputedStyle(element).visibility !== 'hidden';
                };
                const describe = (element) => {
                    const rect = clip(element);
                    return {
                        id: element.id || null,
                        tag: element.tagName.toLowerCase(),
                        href: element.getAttribute('href'),
                        text: (element.innerText ?? '').trim().slice(0, 60),
                        visible: visible(element) && rect !== null,
                        rect,
                    };
                };
                return {
                    url: location.pathname + location.search,
                    ids: [...document.querySelectorAll('[id]')].map(describe),
                    anchors: [...document.querySelectorAll('a[href]')].map(
                        describe,
                    ),
                };
            },
            [width, height],
        );
        await context.close();
    }
} finally {
    await browser.close();
}
writeFileSync(
    path.join(outputDirectory, 'html.json'),
    JSON.stringify(results, null, 1),
);
