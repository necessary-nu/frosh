export function mount(el, props) {
  const show = ({ label }) => {
    el.textContent = `${label}, mounted as ${props.label}`;
  };
  show(props);
  return {
    update: show,
    unmount: () => {
      el.textContent = "unmounted";
    },
  };
}
