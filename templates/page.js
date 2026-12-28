// Preserve expanded sections and their scroll positions across refreshes.
const key = (d) => (d.closest('section')?.dataset.task ?? '') + '/' +
  (d.dataset.key ?? d.querySelector('summary')?.textContent);

async function refresh() {
  try {
    const response = await fetch('/', { cache: 'no-store' });
    if (!response.ok) throw new Error(response.statusText);
    const page = new DOMParser().parseFromString(await response.text(), 'text/html');
    // Replacing the body would clear the selection.
    if (!getSelection().isCollapsed) return;
    const open = new Set([...document.querySelectorAll('details[open]')].map(key));
    const scrolled = new Map([...document.querySelectorAll('details[open] .scroll')]
      .filter((box) => box.scrollTop > 0)
      .map((box) => [key(box.closest('details')), box.scrollTop]));
    for (const d of page.querySelectorAll('details')) d.open = open.has(key(d));
    document.title = page.title;
    document.body.replaceWith(page.body);
    for (const box of document.querySelectorAll('details[open] .scroll')) {
      const top = scrolled.get(key(box.closest('details')));
      if (top) box.scrollTop = top;
    }
  } catch {
    document.body.classList.add('offline');
  }
}

setInterval(refresh, 3000);
