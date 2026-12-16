/** Defer optical sampling outside the viewport or while the document is hidden. */
export function observeGlassVisibility(element: Element | null, publish: (visible: boolean) => void): () => void {
  if (!element) return () => {};
  let inView = typeof IntersectionObserver === "undefined";
  const update = () => publish(inView && !document.hidden);
  const observer = typeof IntersectionObserver === "undefined" ? null : new IntersectionObserver(entries => {
    inView = entries.some(entry => entry.isIntersecting);
    update();
  }, {rootMargin:"160px"});
  observer?.observe(element);
  document.addEventListener("visibilitychange", update);
  update();
  return () => { observer?.disconnect(); document.removeEventListener("visibilitychange", update); };
}
