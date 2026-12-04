(() => {
  const field = document.querySelector("#workspace-file-field");
  const file = document.querySelector("#workspace-file");
  const status = document.querySelector("#workspace-file-status");
  const source = document.querySelector("#lean");
  const exact = document.querySelector("#workspace-exact");
  if (!field || !file || !status || !source || !exact) return;

  field.hidden = false;
  source.addEventListener("input", () => {
    exact.value = "";
    status.textContent = "";
  });

  file.addEventListener("change", async () => {
    const selected = file.files[0];
    if (!selected) return;
    if (selected.size > 256 * 1024) {
      status.textContent = "Choose a Lean file that is 256 KiB or smaller.";
      file.value = "";
      return;
    }
    try {
      const bytes = new Uint8Array(await selected.arrayBuffer());
      const contents = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
      if (file.files[0] !== selected) return;
      let encoded = "";
      for (let offset = 0; offset < bytes.length; offset += 8192) {
        encoded += String.fromCharCode(...bytes.subarray(offset, offset + 8192));
      }
      exact.value = btoa(encoded);
      source.value = contents;
      status.textContent = "Loaded " + selected.name + ".";
    } catch {
      status.textContent = "QED could not read the file as UTF-8. Choose another file or paste the source.";
      file.value = "";
    }
  });
})();
