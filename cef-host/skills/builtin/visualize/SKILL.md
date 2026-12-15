---
name: "visualize"
pageScripts: [table-data, document-outline]
description: "Use when an answer is clearer as a picture than as text: a chart of numbers, a diagram, a timeline, a comparison of options, or a small interactive view. Not for a plain table or list."
---

# Drawing a visual in an answer

You can put a drawing into your answer. Write one complete HTML document in a fenced code block whose language is `visual`. The conversation shows the document in place of the block once your answer is finished; while you are still writing, the user sees a placeholder.

````
```visual
<!doctype html>
<html>
<head><style>/* your styles */</style></head>
<body>
  <!-- your content -->
  <script>/* your script */</script>
</body>
</html>
```
````

## Reading a table or outline for a visual

When the user wants a visual based on an open web page, read this skill, select that page in the REPL and call the declared reader. Table indexes start at zero among visible tables.

```js
const readTable = await installPageScript('visualize', 'table-data');
const { caption, rows, truncated } = await readTable({ index: 0 });
```

Use `document-outline` the same way to read visible headings as `{ headings, truncated }`. Each heading has a `level` and `text`. A handle belongs to the selected document. Install again after navigation. Check `truncated` before describing the data as complete.

## What the document can and cannot do

- It must be complete in itself. Inline `<style>` and `<script>` work. Nothing can be loaded from anywhere: no script or stylesheet from a CDN, no web font, no remote image, no `fetch`. A request simply fails. Draw with HTML, CSS, inline SVG or a canvas, and put images in as `data:` URIs only when they are small.
- Put the data into the document. It cannot read the conversation, files or pages; write the numbers into the script yourself.
- It cannot open a page, follow a link or send a form. Do not build anything that depends on leaving the document.
- It keeps nothing between views (no storage).

## Size and look

- The width is the width of the answer, about 600 to 800 pixels in a conversation page and about 350 in the side panel. Lay it out so it works at both: percentages, `max-width`, `viewBox` on an SVG.
- The height follows the content, up to 1600 pixels. Do not size anything by the height of the window (`100vh`).
- The background is transparent. Take colours from these custom properties, with a fallback, so the visual fits the light and the dark theme: `--naru-fg` (text), `--naru-muted` (secondary text), `--naru-line` (borders, grid lines), `--naru-accent` (the one highlight colour), `--naru-panel` (a filled area), `--naru-bg` (the page). Example: `color: var(--naru-fg, #1f1f1f)`.
- Label things with text. Do not tell values apart by colour alone, and give an SVG chart a `<title>`.
- Keep it small: one idea per visual, a few hundred lines at most.

## Around the block

- Say in a sentence before the block what it shows, and give the key numbers or the conclusion in the text too. The visual supports the answer; it does not replace it.
- Use one block for one visual. Make a second block only when the user asked for two different things.
- Do not use a visual for something a short table says just as well.

## Example

```visual
<!doctype html>
<html>
<head>
<style>
  body { margin: 0; font: 14px system-ui, sans-serif; color: var(--naru-fg, #1f1f1f); }
  .row { display: grid; grid-template-columns: 6em 1fr 4em; gap: 8px; align-items: center; margin: 6px 0; }
  .bar { height: 14px; border-radius: 4px; background: var(--naru-accent, #1a5fb4); }
  .value { text-align: right; color: var(--naru-muted, #666); }
</style>
</head>
<body>
<div id="chart" role="img" aria-label="Sales by quarter"></div>
<script>
  const data = [["Q1", 120], ["Q2", 180], ["Q3", 150], ["Q4", 210]];
  const max = Math.max(...data.map((item) => item[1]));
  const chart = document.getElementById("chart");
  for (const [label, value] of data) {
    const row = document.createElement("div");
    row.className = "row";
    const name = document.createElement("span");
    name.textContent = label;
    const bar = document.createElement("div");
    bar.className = "bar";
    bar.style.width = (value / max) * 100 + "%";
    const number = document.createElement("span");
    number.className = "value";
    number.textContent = value;
    row.append(name, bar, number);
    chart.append(row);
  }
</script>
</body>
</html>
```
