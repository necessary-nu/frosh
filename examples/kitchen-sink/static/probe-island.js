let mounts = 0;

export function mount(el) {
  mounts += 1;
  window.__liveProbes = (window.__liveProbes ?? 0) + 1;
  el.textContent = `probe ${mounts}`;
  return () => {
    window.__liveProbes -= 1;
  };
}
