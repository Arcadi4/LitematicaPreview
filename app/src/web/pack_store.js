function openDatabase() {
  return new Promise((resolve, reject) => {
    const request = indexedDB.open("litematica-preview-packs", 1);
    request.onupgradeneeded = () => request.result.createObjectStore("packs", { keyPath: "id" });
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
}

async function transaction(mode, action, signal) {
  const db = await openDatabase();
  try {
    return await new Promise((resolve, reject) => {
      signal?.throwIfAborted();
      const tx = db.transaction("packs", mode);
      const request = action(tx.objectStore("packs"));
      // A successful put can still be rolled back at commit (e.g. quota exceeded).
      tx.oncomplete = () => resolve(request.result);
      tx.onabort = () => reject(tx.error);
      if (signal) signal.onabort = () => tx.abort();
    });
  } finally {
    if (signal) signal.onabort = null;
    db.close();
  }
}

export async function loadPacks() {
  const rows = await transaction("readonly", store => store.getAll());
  return new Map(rows.map(({ id, file }) => [id, file]));
}

export async function savePack(id, file, signal) {
  await transaction("readwrite", store => store.put({ id, file }), signal);
}

export async function deletePack(id) {
  await transaction("readwrite", store => store.delete(id));
}
