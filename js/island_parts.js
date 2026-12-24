// `frosh build --release` puts this at the end of the script that starts the
// WASM module, with the files that hold the code of islands.

// `files` has the URLs for each island that is not in the main module, relative to
// `base`: its own code, and what it shares with a few others. `main` answers the
// exports of the main module, whose memory and tables all of them use.
// [spec:frosh:req:islands.load-on-use]
export function installIslandParts(env, main, base, files) {
  const loads = new Map();
  const load = async (file) => {
    const response = await env.fetch(new URL(file, base));
    if (!response.ok) throw new Error(`${file} answered with ${response.status}`);
    const code = await response.arrayBuffer();
    await env.WebAssembly.instantiate(code, { __wasm_split: main() });
  };
  // Each once, since the code of one sets up data that islands then change. One that
  // failed did not get that far, so the next page to have its island asks again.
  const loadOnce = (file) => {
    if (!loads.has(file)) loads.set(file, load(file));
    const loading = loads.get(file);
    loading.catch(() => loads.delete(file));
    return loading;
  };
  // Answers nothing for an island in the main module.
  env.__froshLoadIsland = (name) =>
    Object.hasOwn(files, name) ? Promise.all(files[name].map(loadOnce)) : undefined;
}
