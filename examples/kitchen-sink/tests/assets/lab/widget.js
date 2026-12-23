export function mount(el, { label }) {
  const button = document.createElement("button");
  let clicks = 0;
  const draw = () => {
    button.textContent = `${label}: ${clicks}`;
  };
  button.addEventListener("click", () => {
    clicks += 1;
    draw();
  });
  draw();
  el.replaceChildren(button);
  return () => {
    window.__labUnmounted = [...(window.__labUnmounted ?? []), label];
  };
}
