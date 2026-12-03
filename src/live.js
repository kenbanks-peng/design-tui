// Patch only generated CSS and text: keep the document, focus, and open details.
(() => {
  let version = -1;
  let failures = 0;
  const endpoint = new URL('state', document.currentScript.src);
  const selectors = ['.brand', '.lead', '#attribution', '#source pre',
    'footer span:first-child', '.swatch code'];

  async function poll() {
    try {
      endpoint.searchParams.set('version', version);
      const response = await fetch(endpoint, {
        cache: 'no-store', signal: AbortSignal.timeout(3000),
      });
      if (response.status !== 204) {
        if (!response.ok) throw new Error(`Preview returned ${response.status}`);
        const update = await response.json();
        // This HTML is generated and escaped by Rust, never raw DESIGN.md markup.
        const next = new DOMParser().parseFromString(update.html, 'text/html');
        const x = window.scrollX;
        const y = window.scrollY;
        const sourceScroll = document.querySelector('#source pre').scrollTop;
        document.querySelector('style').textContent = next.querySelector('style').textContent;
        document.title = next.title;
        document.querySelector('meta[name="color-scheme"]').content =
          next.querySelector('meta[name="color-scheme"]').content;
        for (const selector of selectors) {
          const nodes = document.querySelectorAll(selector);
          next.querySelectorAll(selector).forEach((node, index) => {
            nodes[index].textContent = node.textContent;
          });
        }
        document.querySelector('#source pre').scrollTop = sourceScroll;
        window.scrollTo({ left: x, top: y, behavior: 'instant' });
        version = update.version;
      }
      failures = 0;
    } catch {
      // Keep the last page visible after the picker exits; stop retrying shortly.
      failures += 1;
    }
    if (failures < 5) window.setTimeout(poll, 180);
  }
  poll();
})();
