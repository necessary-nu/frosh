export function mount(el, props, ctx) {
  const signal = ctx.signal(props.signal);
  const button = document.createElement("button");
  const show = (value) => {
    button.textContent = `JS: ${value}`;
  };
  button.addEventListener("click", () => signal.set(signal.get() + 1));
  show(signal.get());
  el.replaceChildren(button);
  return signal.subscribe(show);
}
