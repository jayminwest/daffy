// dash-audit's measurement of one page at one width (xtask/src/audit/rules.rs,
// charts.rs and craft.rs hold the rules). Evaluated over the DevTools protocol;
// returns plain JSON.
(() => {
  const de = document.documentElement;
  const px = (v) => Math.round(v * 10) / 10;
  // A short CSS path: up to an id or four levels.
  const sel = (el) => {
    const parts = [];
    for (let e = el; e && e.nodeType === 1 && parts.length < 4; e = e.parentElement) {
      let s = e.tagName.toLowerCase();
      if (e.id) { parts.unshift(s + '#' + e.id); break; }
      s += [...e.classList].slice(0, 2).map((c) => '.' + c).join('');
      const p = e.parentElement;
      if (p) {
        const same = [...p.children].filter((c) => c.tagName === e.tagName);
        if (same.length > 1) s += ':nth-of-type(' + (same.indexOf(e) + 1) + ')';
      }
      parts.unshift(s);
      if (s === 'body') break;
    }
    return parts.join(' > ');
  };
  // Drawn: not under display: none, nor in a closed <details>.
  const visible = (el) => (el.checkVisibility ? el.checkVisibility() : el.getClientRects().length > 0);
  // Rendered lines of an element's text: the distinct rows of its text boxes.
  const lines = (el) => {
    const mids = [];
    const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
    const range = document.createRange();
    for (let t = walk.nextNode(); t; t = walk.nextNode()) {
      if (!t.data.trim() || !visible(t.parentElement)) continue;
      range.selectNodeContents(t);
      for (const b of range.getClientRects()) {
        if (b.width < 1 || b.height < 1) continue;
        const m = (b.top + b.bottom) / 2;
        if (!mids.some((x) => Math.abs(x - m) < 6)) mids.push(m);
      }
    }
    return mids.length;
  };

  // A mark's hover: a title attribute, or a <title> child with text.
  const titled = (el) => el.hasAttribute('title')
    || [...el.children].some((c) => c.tagName.toLowerCase() === 'title' && c.textContent.trim());

  const scrollers = [];
  for (const el of document.body.querySelectorAll('*')) {
    if (el.clientWidth === 0 || el.scrollWidth <= el.clientWidth + 1 || !visible(el)) continue;
    const ox = getComputedStyle(el).overflowX;
    const block = el.matches('pre, textarea, .code, .json, .log');
    if (!block && ox !== 'auto' && ox !== 'scroll') continue;
    scrollers.push({ sel: sel(el), scrollWidth: el.scrollWidth, clientWidth: el.clientWidth,
      tbox: el.classList.contains('tbox'), tabs: el.matches('nav.tabs'), block });
  }

  const cells = [];
  for (const el of document.querySelectorAll('td, th, dd')) {
    if (!visible(el)) continue;
    const n = lines(el);
    if (n < 2) continue;
    cells.push({ sel: sel(el), chars: el.innerText.trim().length, lines: n,
      width: px(el.getBoundingClientRect().width) });
  }

  const oneline = [];
  const kinds = [['.id', 'id'], ['.num', 'num'], ['.time', 'time'], ['.st', 'st'], ['th, dt', 'label']];
  for (const [q, kind] of kinds) {
    for (const el of document.querySelectorAll(q)) {
      if (!visible(el)) continue;
      const n = lines(el);
      if (n > 1) oneline.push({ sel: sel(el), kind, lines: n });
    }
  }

  const panes = [];
  for (const cols of document.querySelectorAll('.cols')) {
    const main = cols.querySelector(':scope > .grow');
    const side = cols.querySelector(':scope > .fix');
    if (!main || !side || !visible(main) || !visible(side)) continue;
    const m = main.getBoundingClientRect();
    const s = side.getBoundingClientRect();
    const beside = Math.abs(m.top - s.top) < 2 && (s.left >= m.right - 1 || s.right <= m.left + 1);
    panes.push({ sel: sel(cols), beside, sideWidth: px(s.width), sideHeight: px(s.height),
      mainHeight: px(m.height) });
  }

  // Invariant 1 past the document's width: the outermost boxes, and the
  // text of a box, that run past the viewport's edges as drawn (cut by
  // each ancestor that clips or scrolls). A box under `container-type`
  // adds nothing to the document's scrollWidth, so that alone misses them.
  const past = [];
  const vw = de.clientWidth;
  const out = (l, r) => l < -1 || r > vw + 1;
  for (const el of document.body.querySelectorAll('*')) {
    if (past.some((p) => p.el.contains(el)) || !visible(el)) continue;
    const r = el.getBoundingClientRect();
    let { left, right } = r;
    // Text that runs out of its box: the box's own text nodes.
    if (getComputedStyle(el).overflowX === 'visible' && el.scrollWidth > el.clientWidth + 1) {
      const range = document.createRange();
      for (const t of el.childNodes) {
        if (t.nodeType !== 3 || !t.data.trim()) continue;
        range.selectNodeContents(t);
        const b = range.getBoundingClientRect();
        if (b.width >= 1) { left = Math.min(left, b.left); right = Math.max(right, b.right); }
      }
    }
    if (r.width < 1 && r.height < 1 && right - left < 1) continue;
    if (!out(left, right)) continue;
    for (let a = el.parentElement; a && a !== document.body; a = a.parentElement) {
      if (getComputedStyle(a).overflowX === 'visible') continue;
      const b = a.getBoundingClientRect();
      left = Math.max(left, b.left);
      right = Math.min(right, b.right);
    }
    if (right - left >= 1 && out(left, right)) past.push({ el, sel: sel(el), left: px(left), right: px(right) });
  }

  const sideMin = parseFloat(getComputedStyle(de).getPropertyValue('--side-min'));
  return {
    viewport: de.clientWidth, scrollWidth: de.scrollWidth, scrollHeight: de.scrollHeight,
    sideMin: Number.isFinite(sideMin) ? sideMin : null, scrollers, cells, oneline, panes,
    past: past.map(({ sel, left, right }) => ({ sel, left, right })),
    charts: charts(), craft: craft(),
  };

  // Charts and the page frame (invariants 11 to 15): what a page has of
  // them, none on a page with none.
  function charts() {
    // Drawn and not hidden: a phone's hidden x label keeps its place but
    // shows nothing.
    const shown = (el) => (el.checkVisibility
      ? el.checkVisibility({ visibilityProperty: true }) : visible(el));
    // The box of an element's text as laid out, past any clip of its box.
    const ink = (el) => {
      const walk = document.createTreeWalker(el, NodeFilter.SHOW_TEXT);
      const range = document.createRange();
      let r = null;
      for (let t = walk.nextNode(); t; t = walk.nextNode()) {
        if (!t.data.trim()) continue;
        range.selectNodeContents(t);
        for (const b of range.getClientRects()) {
          if (b.width < 1 || b.height < 1) continue;
          r = r ? { left: Math.min(r.left, b.left), right: Math.max(r.right, b.right),
            top: Math.min(r.top, b.top), bottom: Math.max(r.bottom, b.bottom) }
            : { left: b.left, right: b.right, top: b.top, bottom: b.bottom };
        }
      }
      return r;
    };

    // The left and right of an element's box as drawn: cut by each
    // ancestor below `stop` that clips or scrolls.
    const drawn = (el, stop) => {
      const r = el.getBoundingClientRect();
      let { left, right } = r;
      for (let a = el.parentElement; a && a !== stop; a = a.parentElement) {
        if (getComputedStyle(a).overflowX === 'visible') continue;
        const b = a.getBoundingClientRect();
        left = Math.max(left, b.left);
        right = Math.min(right, b.right);
      }
      return { left, right };
    };

    const figures = [];
    for (const f of document.querySelectorAll('figure.chart')) {
      if (!visible(f)) continue;
      const fr = f.getBoundingClientRect();
      let over = 0;
      let what = null;
      // An svg inside an svg is left out: its box is its marks', which the
      // svg around it clips.
      for (const el of f.querySelectorAll('.plot, svg, table, .legend, .xax, .yax')) {
        if (!visible(el) || (el.parentElement && el.parentElement.closest('svg'))) continue;
        const r = drawn(el, f);
        const o = Math.max(r.right - fr.right, fr.left - r.left);
        if (o > over) { over = o; what = el; }
      }
      const cap = f.querySelector(':scope > figcaption');
      const legend = f.querySelector(':scope > .legend');
      figures.push({ sel: sel(f), width: px(fr.width), scrollWidth: f.scrollWidth,
        clientWidth: f.clientWidth, over: px(over), overSel: what ? sel(what) : null,
        captionLines: cap ? lines(cap) : 0,
        captionWidth: cap ? cap.scrollWidth : 0, captionRoom: cap ? cap.clientWidth : 0,
        legendItems: legend ? legend.children.length : null });
    }

    // The figures of each chart row, and where each one's content ends:
    // its lowest caption, legend, plot drawing, table or line of text (a
    // line of text by its ink: a grid track may stretch its box).
    const rows = [];
    for (const row of document.querySelectorAll('.row')) {
      const figs = [];
      for (const f of row.querySelectorAll(':scope > figure.chart')) {
        if (!visible(f)) continue;
        const r = f.getBoundingClientRect();
        let end = r.top;
        for (const el of f.querySelectorAll(
          ':scope > figcaption, :scope > .legend, svg, table, .xax, .yax, :scope > p, :scope > details')) {
          if (!visible(el)) continue;
          const text = el.parentElement === f && el.tagName === 'P' ? ink(el) : null;
          end = Math.max(end, (text || el.getBoundingClientRect()).bottom);
        }
        figs.push({ sel: sel(f), top: px(r.top), bottom: px(r.bottom), height: px(r.height),
          content: px(end - r.top) });
      }
      if (figs.length) rows.push({ sel: sel(row), figures: figs });
    }

    // The labels each axis shows, and any two whose text overlaps.
    const axes = [];
    for (const ax of document.querySelectorAll('.xax, .yax, table.heat > thead > tr')) {
      if (!visible(ax)) continue;
      const labels = [];
      for (const l of ax.children) {
        if (!shown(l) || !l.textContent.trim()) continue;
        const r = ink(l);
        if (r) labels.push({ text: l.textContent.trim(), r });
      }
      let overlap = null;
      for (let i = 0; i < labels.length && !overlap; i++) {
        for (let j = i + 1; j < labels.length && !overlap; j++) {
          const a = labels[i].r;
          const b = labels[j].r;
          const x = Math.min(a.right, b.right) - Math.max(a.left, b.left);
          const y = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
          if (x > 1 && y > 1) overlap = { a: labels[i].text, b: labels[j].text, px: px(x) };
        }
      }
      axes.push({ sel: sel(ax), y: ax.classList.contains('yax'), cat: !!ax.closest('.plot.cat'),
        labels: labels.length, overlap });
    }

    // The marks of each plot and the ones with no title: every shape but a
    // grid line (a line with no class), every cell of a heatmap.
    const plots = [];
    for (const p of document.querySelectorAll('.plot, svg.spark')) {
      if (p.parentElement && p.parentElement.closest('.plot')) continue;
      const marks = [...p.querySelectorAll(
        'rect, circle, ellipse, path, polygon, polyline, line[class], table.heat td')];
      const bare = marks.filter((m) => !titled(m));
      plots.push({ sel: sel(p), marks: marks.length, untitled: bare.length,
        first: bare.length ? sel(bare[0]) : null });
    }

    const menu = new Set(document.querySelectorAll('header.hd .menu b, header.hd .menu [aria-current]'));
    const frame = { curTabs: document.querySelectorAll('.tabs .cur').length, boldMenu: menu.size };
    return { figures, rows, axes, plots, frame };
  }
  // Visual craft (invariants 17 to 24): what each needs, with no
  // threshold; a list holds only what may breach, so that a page of
  // thousands of marks stays small.
  function craft() {
    const cs = (el) => getComputedStyle(el);
    const len = (name) => parseFloat(cs(de).getPropertyValue(name));
    // A color token as computed (rgb()), read off a probe; CSSOM is not
    // the style attribute the page's policy blocks.
    const color = (name) => {
      const d = document.createElement('div');
      d.style.backgroundColor = 'var(' + name + ')';
      document.body.appendChild(d);
      const c = cs(d).backgroundColor;
      d.remove();
      return c;
    };
    const tokens = { s4: len('--s4'), s5: len('--s5'), field: color('--field') };

    // 17: each mark above zero drawn smaller than SMALL px along its axis:
    // a column or a bar whole (its parts are the stacks' rule), a span or
    // a spark's column alone. A zero width or height attribute draws
    // nothing, whatever the stroke. A mark is above zero unless its title
    // reads 0: a title's value is its last number, with its unit (`1,234`,
    // `4.1 KB`, `$0.0123`, `1.2 s`).
    const units = { B: 1, KB: 1024, MB: 1024 * 1024, GB: 1024 ** 3 };
    const value = (el) => {
      const t = [...el.children].find((c) => c.tagName.toLowerCase() === 'title');
      const m = /\$?(\d[\d,]*(?:\.\d+)?)\s*(B|KB|MB|GB|s)?\s*$/.exec(t ? t.textContent : '');
      return m ? parseFloat(m[1].replace(/,/g, '')) * (units[m[2]] || 1) : null;
    };
    const SMALL = 8;
    const drawn = (r, axis) => {
      const written = r[axis] && r[axis].baseVal ? r[axis].baseVal.value : 1;
      if (written <= 0) return null;
      const b = r.getBoundingClientRect();
      const s = cs(r);
      const stroke = s.stroke !== 'none' ? parseFloat(s.strokeWidth) || 0 : 0;
      return { lo: axis === 'width' ? b.left : b.top, hi: (axis === 'width' ? b.right : b.bottom) + stroke };
    };
    const small = [];
    const mark = (el, rects, axis, kind) => {
      const live = rects.filter((r) => titled(r) && !r.classList.contains('track') && value(r) !== 0);
      if (!live.length) return;
      const boxes = live.map((r) => drawn(r, axis)).filter((b) => b);
      const size = boxes.length ? Math.max(...boxes.map((b) => b.hi)) - Math.min(...boxes.map((b) => b.lo)) : 0;
      if (size < SMALL) small.push({ sel: sel(el), kind, size: px(size) });
    };
    const rectsOf = (el) => [...el.querySelectorAll(':scope > rect')];
    for (const p of document.querySelectorAll('.plot.vbars, .plot.hbars, .plot.tl, svg.spark')) {
      if (!visible(p)) continue;
      if (p.matches('.vbars')) for (const c of p.querySelectorAll(':scope > svg > svg')) mark(c, rectsOf(c), 'height', 'column');
      if (p.matches('.hbars')) for (const s of p.querySelectorAll(':scope > svg')) mark(s, rectsOf(s), 'width', 'bar');
      if (p.matches('.tl')) for (const r of p.querySelectorAll('svg > rect')) mark(r, [r], 'width', 'span');
      if (p.matches('.spark')) for (const r of rectsOf(p)) mark(r, [r], 'height', 'column');
    }
    const stacks = [];
    for (const col of document.querySelectorAll('.plot.vbars svg svg')) {
      if (!visible(col)) continue;
      const parts = [...col.querySelectorAll(':scope > rect')].filter((r) => titled(r))
        .map((r) => ({ px: px(r.getBoundingClientRect().height), value: value(r) }));
      if (parts.length > 1 && parts.every((p) => p.value !== null)) stacks.push({ sel: sel(col), parts });
    }

    // 18: the border of each side and the background of every card and
    // plot well.
    const sides = (el) => ['Top', 'Right', 'Bottom', 'Left'].map((k) => {
      const s = cs(el);
      return s['border' + k + 'Style'] === 'none' ? 0 : px(parseFloat(s['border' + k + 'Width']));
    });
    const surfaces = [];
    const surface = (el, kind) => {
      if (visible(el)) surfaces.push({ sel: sel(el), kind, border: sides(el), background: cs(el).backgroundColor });
    };
    for (const f of document.querySelectorAll('figure.chart')) surface(f, f.matches('.cells figure.chart.mini') ? 'mini' : 'chart');
    for (const c of document.querySelectorAll('.cells > *')) if (!c.matches('figure.chart.mini')) surface(c, 'cell');
    for (const t of document.querySelectorAll('.tile')) surface(t, 'tile');
    for (const p of document.querySelectorAll('.plot.vbars, .plot.line, .plot.scat')) {
      const svg = p.querySelector(':scope > svg');
      if (svg) surface(svg, 'well');
    }

    // 19: every chart detail table and where it stands, drawn or not.
    const tables = [];
    for (const d of document.querySelectorAll('details.more')) {
      const s = d.querySelector(':scope > summary');
      if (!s || !/show table \(\d+ rows?\)\s*$/.test(s.textContent)) continue;
      const f = d.parentElement;
      tables.push({ sel: sel(d), inFigure: !!f && f.matches('figure.chart'), last: !!f && f.lastElementChild === d });
    }

    // 20: x labels whose text is wider than their box, or hidden in a
    // plot of buckets; the tops of the tabs.
    const labels = [];
    for (const l of document.querySelectorAll('.xax > *, table.heat > thead th')) {
      if (!l.textContent.trim() || !visible(l.parentElement)) continue;
      const cat = !!l.closest('.plot.vbars.cat');
      const shown = l.checkVisibility ? l.checkVisibility({ visibilityProperty: true }) : visible(l);
      if (shown ? l.scrollWidth > l.clientWidth : cat) {
        labels.push({ sel: sel(l), text: l.textContent.trim(), shown, cat,
          scrollWidth: l.scrollWidth, clientWidth: l.clientWidth });
      }
    }
    const tabs = [];
    for (const n of document.querySelectorAll('nav.tabs')) {
      const tops = [...n.querySelectorAll(':scope > .tab')].filter(visible).map((t) => px(t.getBoundingClientRect().top));
      if (tops.length) tabs.push({ sel: sel(n), tops });
    }

    // 21: how far the text of each dl.kv > dd starts from its box's left:
    // the leftmost box of its first line (text, or a control or drawing),
    // a summary's from the summary's own left (its marker is not text).
    const kv = [];
    for (const dd of document.querySelectorAll('dl.kv > dd')) {
      if (!visible(dd)) continue;
      const boxes = [];
      const walk = document.createTreeWalker(dd, NodeFilter.SHOW_TEXT | NodeFilter.SHOW_ELEMENT);
      const range = document.createRange();
      for (let n = walk.nextNode(); n; n = walk.nextNode()) {
        if (n.nodeType === 1) {
          if (n.matches('svg, img, input, select, button, textarea') && visible(n)) boxes.push(n.getBoundingClientRect());
          continue;
        }
        if (!n.data.trim() || !visible(n.parentElement)) continue;
        const summary = n.parentElement.closest('summary');
        if (summary && dd.contains(summary)) { boxes.push(summary.getBoundingClientRect()); continue; }
        range.selectNodeContents(n);
        for (const b of range.getClientRects()) if (b.width >= 1 && b.height >= 1) boxes.push(b);
      }
      if (!boxes.length) continue;
      const top = Math.min(...boxes.map((b) => b.top));
      const start = Math.min(...boxes.filter((b) => b.top < top + 2).map((b) => b.left));
      const s = cs(dd);
      const left = dd.getBoundingClientRect().left + parseFloat(s.borderLeftWidth) + parseFloat(s.paddingLeft);
      const offset = px(start - left);
      if (Math.abs(offset) > 0.5) kv.push({ sel: sel(dd), num: dd.classList.contains('num'), offset });
    }

    // 22: the computed gaps of each row of cards, and the margin above
    // each h2 that is not first in its box.
    const gaps = [];
    for (const g of document.querySelectorAll('.row, .cells, .tiles')) {
      if (!visible(g)) continue;
      const s = cs(g);
      gaps.push({ sel: sel(g), row: parseFloat(s.rowGap) || 0, column: parseFloat(s.columnGap) || 0 });
    }
    const heads = [];
    for (const h of document.querySelectorAll('h2')) {
      if (!visible(h)) continue;
      let before = h.previousElementSibling;
      while (before && !visible(before)) before = before.previousElementSibling;
      if (before) heads.push({ sel: sel(h), top: parseFloat(cs(h).marginTop) || 0 });
    }

    // 23: the least and the most width of the columns of each heatmap,
    // the cells of its first body row.
    const heats = [];
    for (const t of document.querySelectorAll('table.heat')) {
      if (!visible(t)) continue;
      const row = t.querySelector(':scope > tbody > tr');
      const widths = row ? [...row.querySelectorAll(':scope > td')].map((d) => d.getBoundingClientRect().width) : [];
      if (widths.length < 2) continue;
      const exact = (v) => Math.round(v * 100) / 100;
      heats.push({ sel: sel(t), columns: widths.length, least: exact(Math.min(...widths)), most: exact(Math.max(...widths)) });
    }
    // 24: where the plot of each figure of a line of a chart row starts,
    // from the figure's top (the figures of a line start level and share
    // their tracks); a line of one plot, or of plots level within half a
    // pixel, is left out. A figure with no plot (meters, `None in range.`)
    // has nothing to line up.
    const levels = [];
    for (const row of document.querySelectorAll('.row')) {
      if (!visible(row)) continue;
      const line = [];
      for (const f of row.querySelectorAll(':scope > figure.chart')) {
        const p = visible(f) && [...f.querySelectorAll(':scope > .plot')].find(visible);
        if (!p) continue;
        const top = f.getBoundingClientRect().top;
        let l = line.find((g) => Math.abs(g.top - top) < 1);
        if (!l) line.push(l = { top, tops: [] });
        l.tops.push(px(p.getBoundingClientRect().top - top));
      }
      for (const l of line) {
        if (l.tops.length > 1 && Math.max(...l.tops) - Math.min(...l.tops) > 0.5) levels.push({ sel: sel(row), tops: l.tops });
      }
    }
    return { tokens, small, stacks, surfaces, tables, labels, tabs, kv, gaps, heads, heats, levels };
  }
})()
