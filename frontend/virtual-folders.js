/* One logical canvas per pane. Positions are shared by mouse, keyboard and reveal. */
window.VirtualFolders = (() => {
  function layout(pane, t) {
    const width = Math.max(1, pane.el.clientWidth - 24);
    const key = [width, t.vm, t.groupBy, iconSize, t.search].join('|');
    if (pane.layout?.key === key && pane.layout.entries === t.filtered) return pane.layout;
    const list = t.vm === 'list',
      tile = t.vm === 'tiles',
      gap = list ? 0 : tile ? 8 : 4;
    const cell = tile ? 230 : { sm: 80, md: 100, lg: 140, xl: 200 }[iconSize] || 100;
    const cols = list ? 1 : Math.max(1, Math.floor((width + gap) / (cell + gap)));
    const height = list
      ? 28
      : tile
        ? 74
        : ({ sm: 100, md: 118, lg: 152, xl: 208 }[iconSize] || 118) + (t.search ? 18 : 0);
    const groups = new Map(),
      names = new Set(),
      duplicates = new Set();
    const grouped = t.groupBy === 'type' || t.groupBy === 'date';
    if (!grouped) groups.set('', t.filtered);
    if (grouped || (t.search && t.vm === 'grid')) for (const entry of t.filtered) {
      const name =
        t.groupBy === 'type'
          ? fileCategory(entry)
          : t.groupBy === 'date'
            ? entry.modified || 'Desconocida'
            : '';
      if (grouped) {
        if (!groups.has(name)) groups.set(name, []);
        groups.get(name).push(entry);
      }
      if (t.search && t.vm === 'grid') {
        if (names.has(entry.name)) duplicates.add(entry.name);
        names.add(entry.name);
      }
    }
    let total = 0;
    const sections = [];
    for (const [name, items] of groups) {
      const top = total,
        head = (name ? 28 : 0) + (list ? 26 : 0),
        start = top + head;
      total = start + Math.ceil(items.length / cols) * height;
      sections.push({ name, items, top, start, end: total });
    }
    return (pane.layout = {
      entries: t.filtered,
      key,
      sections,
      cols,
      height,
      gap,
      total,
      duplicates,
    });
  }
  function visible(layout, scroll, viewport) {
    const groups = [];
    const low = Math.max(0, scroll - 2 * layout.height),
      high = scroll + viewport + 2 * layout.height;
    for (const section of layout.sections) {
      if (section.end < low) continue;
      if (section.top > high) break;
      const row = Math.max(0, Math.floor((low - section.start) / layout.height));
      const end = Math.max(1, Math.ceil((high - section.start) / layout.height));
      groups.push({ ...section, row, items: section.items.slice(row * layout.cols, end * layout.cols) });
    }
    return groups;
  }
  // Keyboard reveal is occasional. Normal scrolling needs no per-path position map.
  function position(layout, path) {
    for (const section of layout.sections) {
      const i = section.items.findIndex(item => item.path === path);
      if (i >= 0) return section.start + Math.floor(i / layout.cols) * layout.height;
    }
  }
  return { layout, visible, position };
})();
