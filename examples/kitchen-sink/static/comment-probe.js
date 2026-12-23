export function mount(el, props, ctx) {
  const thread = ctx.signal(props.thread);
  const button = document.createElement("button");
  const show = () => {
    const { comment } = ctx.resolveSignals(props);
    const { comment: shared, count, edited = null } = ctx.resolveSignals(thread.get());
    button.textContent = `${JSON.stringify([comment, shared])} ${count.get()} ${edited}`;
  };
  button.addEventListener("click", () => thread.set({ ...thread.get(), edited: "JS" }));
  show();
  el.replaceChildren(button);
  return thread.subscribe(show);
}
