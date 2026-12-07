import type { Fragment, Node as PMNode, ResolvedPos, Slice } from "@tiptap/pm/model";

function leafText(node: PMNode): string {
  return node.type.name === "hardBreak" ? "\n" : node.type.spec.leafText?.(node) ?? "";
}

export function clipboardText(slice: Slice, from: ResolvedPos): string {
  return fragmentText(slice.content, 0, from, from.depth - slice.openStart + 1);
}

function fragmentText(content: Fragment, indent = 0, from?: ResolvedPos, depth = 0): string {
  const blocks: string[] = [];
  content.forEach((node, _offset, index) => {
    const start = index === 0 ? from : undefined;
    if (node.type.name === "table") {
      const rows: string[] = [];
      node.forEach((row) => {
        const cells: string[] = [];
        row.forEach((cell) => {
          cells.push(fragmentText(cell.content).replace(/\r?\n|\t/g, " ").trim());
        });
        rows.push(cells.join("\t"));
      });
      blocks.push(rows.join("\r\n"));
    } else if (/^(orderedList|bulletList|taskList)$/.test(node.type.name)) {
      const firstNumber = (node.attrs.start ?? 1)
        + (start && depth <= start.depth ? start.index(depth) : 0);
      node.forEach((item, _itemOffset, itemIndex) => {
        const marker = node.type.name === "orderedList" ? `${firstNumber + itemIndex}. `
          : node.type.name === "taskList" ? (item.attrs.checked ? "- [x] " : "- [ ] ") : "- ";
        const padding = " ".repeat(indent);
        item.forEach((child, _childOffset, childIndex) => {
          const text = fragmentText(item.content.cutByIndex(childIndex, childIndex + 1),
            indent + marker.length, itemIndex === 0 && childIndex === 0 ? start : undefined, depth + 2);
          if (/^(orderedList|bulletList|taskList)$/.test(child.type.name)) {
            blocks.push(text);
          } else {
            const continuation = padding + " ".repeat(marker.length);
            blocks.push((childIndex === 0 ? padding + marker : continuation) + text.replace(/\n/g, "\n" + continuation));
          }
        });
      });
    } else if (node.isTextblock) {
      blocks.push(node.content.textBetween(0, node.content.size, "\n", leafText));
    } else if (node.isLeaf) {
      blocks.push(node.isText ? node.text ?? "" : leafText(node));
    } else {
      blocks.push(fragmentText(node.content, indent, start, depth + 1));
    }
  });
  return blocks.join("\n");
}
