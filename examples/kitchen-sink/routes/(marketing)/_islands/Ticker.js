export function mount(el, props) {
  const button = document.createElement("button");
  button.textContent = `${props.symbol}: 0`;
  let clicks = 0;
  button.onclick = () => {
    clicks += 1;
    button.textContent = `${props.symbol}: ${clicks}`;
  };
  el.append(button);
}
