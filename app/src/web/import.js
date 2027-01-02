// Rune handles hover and drag feedback. Directory handles are only available
// synchronously on DataTransferItem, before the browser clears the drag store.
export function listenDrops(open) {
  window.addEventListener("drop", event => {
    const transfer = event.dataTransfer;
    if (!transfer?.types.includes("Files")) return;
    event.preventDefault();
    const roots = [];
    for (const item of transfer.items) {
      if (item.kind !== "file") continue;
      const entry = item.webkitGetAsEntry?.();
      roots.push(entry?.isDirectory ? entry : item.getAsFile());
    }
    open(roots.length ? roots : Array.from(transfer.files));
  }, true);
}

export async function discover(inputs, extensions, archives, limit, signal) {
  const { collect } = await import(new URL("archive/archive.js", document.baseURI))
    .catch(() => { throw "decoder"; });
  return collect(inputs, extensions.split(","), archives.split(","), limit, signal);
}
