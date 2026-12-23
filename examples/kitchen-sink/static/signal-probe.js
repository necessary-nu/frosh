export function mount(el, props, ctx) {
  const signal = ctx.signal(props.signal);
  const show = (value) => {
    el.textContent = `JS: ${value}`;
  };
  show(signal.get());
  return signal.subscribe(show);
}
