// Reads the output of the random save test with the old app's parser (markdown-it, set up as
// tiptap-markdown does) and compares text and formatting with what the new app shows.
// Usage: MDNOTE_TEST_DUMP=dump.txt test.ps1; node check-markdown-it.cjs dump.txt
const fs = require("fs");
const path = require("path");
const markdownit = require(path.join(__dirname, "../../frontend/node_modules/markdown-it"));

const md = markdownit({ html: true });
const entities = { amp: "&", lt: "<", gt: ">", quot: '"', nbsp: "\u00a0" };
const decode = (s) => s.replace(/&(#x?[\da-f]+|\w+);/gi, (all, name) => {
  if (name[0] !== "#") return entities[name] ?? all;
  return String.fromCodePoint(/^#x/i.test(name) ? parseInt(name.slice(2), 16) : parseInt(name.slice(1), 10));
});

// [tag of the block, [character, formatting] ...] with ProseMirror's treatment of spaces.
function read(html) {
  const out = [];
  const open = [];
  let block = "";
  let space = true; // at the start, after a space or after <br>
  let afterTag = false;
  for (const token of html.match(/<[^>]*>|[^<]+/g) ?? []) {
    if (token[0] === "<") {
      afterTag = true;
      const name = token.match(/^<\/?([\w-]+)/)[1].toLowerCase();
      if (/^(p|h[1-6])$/.test(name)) {
        block ||= name;
      } else if (name === "br") {
        if (token.includes("trailingBreak")) continue;
        while (out.length && out.at(-1)[0] === " ") out.pop();
        out.push(["\n", ""]);
        space = true;
      } else if (token[1] === "/") {
        open.pop();
      } else {
        open.push(decode(token).replace(/^<(b|del|em)\b/, (_, n) => "<" + { b: "strong", del: "s", em: "em" }[n]));
      }
      continue;
    }
    let text = token;
    if (afterTag) text = text.replace(/^\n/, "");
    afterTag = false;
    for (const ch of decode(text.replace(/[ \t\r\n\f]+/g, " "))) {
      if (ch === " " && space) continue;
      space = ch === " ";
      out.push([ch, [...open].sort().join("")]);
    }
  }
  while (out.length && out.at(-1)[0] === " ") out.pop();
  return JSON.stringify([block, out]);
}

let bad = 0;
let count = 0;
for (const record of fs.readFileSync(process.argv[2], "utf8").split("\u0002").filter(Boolean)) {
  const [saved, shown] = record.split("\u0001");
  count++;
  const html = md.render(saved);
  const start = html.indexOf("<p>前</p>");
  const end = html.lastIndexOf("<p>后</p>");
  const old = start === 0 && end > 0 ? read(html.slice("<p>前</p>".length, end).trim()) : "blocks merged";
  if (old !== read(shown) && bad++ < 12) {
    console.log(`--- ${JSON.stringify(saved)}\nold: ${html.trim()}\nnew: ${shown}`);
  }
}
console.log(`${count} checked, ${bad} read differently by the old parser`);
process.exitCode = bad ? 1 : 0;
