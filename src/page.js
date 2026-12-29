// Runs in an isolated world: shares the page's DOM, but the page's scripts can't see or change it.
globalThis.via ||= (() => {
  const refs = [], ids = new WeakMap();
  const SEL = 'a[href],button,input,select,textarea,summary,h1,h2,h3,[contenteditable=""],[contenteditable=true],[onclick],' +
    ['button','link','checkbox','radio','switch','tab','menuitem','option','combobox','textbox','searchbox','slider'].map(r => `[role=${r}]`).join();
  const clean = (s, n = 80) => { s = (s || '').replace(/\s+/g, ' ').trim(); return s.length > n ? s.slice(0, n - 1) + '…' : s; };
  const visible = e => {
    if (e.checkVisibility && !e.checkVisibility({ visibilityProperty: true, opacityProperty: true })) return false;
    const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0;
  };
  const walk = function* (root) {
    for (const e of root.querySelectorAll('*')) { if (e.matches(SEL)) yield e; if (e.shadowRoot) yield* walk(e.shadowRoot); }
  };
  const id = e => { let n = ids.get(e); if (!n) { refs.push(new WeakRef(e)); n = refs.length; ids.set(e, n); } return 'e' + n; };
  const role = e => {
    const r = e.getAttribute('role'); if (r) return r;
    const t = e.tagName.toLowerCase();
    if (t === 'a') return 'link';
    if (/^h[1-6]$/.test(t)) return 'heading';
    if (t === 'input') { const y = e.type; return y === 'submit' || y === 'button' || y === 'reset' || y === 'image' ? 'button' : y === 'text' ? 'input' : y; }
    return t;
  };
  const name = e => {
    const by = (e.getAttribute('aria-labelledby') || '').split(/\s+/).map(i => i && e.getRootNode().getElementById?.(i)?.innerText).filter(Boolean).join(' ');
    const label = e.labels?.length ? [...e.labels].map(l => l.innerText).join(' ') : '';
    const button = e.tagName === 'INPUT' && /^(submit|button|reset)$/.test(e.type) ? e.value || e.type : '';
    const field = /^(INPUT|SELECT|TEXTAREA)$/.test(e.tagName);
    return clean(e.getAttribute('aria-label') || by || label || button || (field ? '' : e.innerText) || e.placeholder || e.title ||
      e.querySelector?.('img[alt]')?.alt || e.querySelector?.('svg title')?.textContent || e.name ||
      (e.tagName === 'A' ? e.pathname + e.search : ''));
  };
  const state = e => {
    const s = [];
    if (e.type === 'checkbox' || e.type === 'radio') { if (e.checked) s.push('checked'); }
    else if (e.type === 'password') { if (e.value) s.push('filled'); }
    else if (e.tagName === 'SELECT') s.push('= ' + JSON.stringify(clean(e.selectedOptions[0]?.text, 40)));
    else if (/^(INPUT|TEXTAREA)$/.test(e.tagName) && role(e) !== 'button' && e.value) s.push('= ' + JSON.stringify(clean(e.value, 40)));
    if (e.getAttribute('aria-expanded') === 'true') s.push('open');
    if (e.disabled || e.getAttribute('aria-disabled') === 'true') s.push('disabled');
    return s.length ? ' ' + s.join(' ') : '';
  };
  // An element by its ref, or by its name when exactly one visible element has it. Never a guess.
  const get = (ref, field) => {
    const n = /^e(\d+)$/.exec(ref);
    if (n) {
      const e = refs[n[1] - 1]?.deref();
      if (!e || !e.isConnected) throw `no element ${ref} on this page`;
      return e;
    }
    const want = clean(ref).toLowerCase(), typed = e => e.isContentEditable || /^(INPUT|SELECT|TEXTAREA)$/.test(e.tagName) && role(e) !== 'button';
    let all = [...walk(document)].filter(e => visible(e) && name(e).toLowerCase() === want && (!field || typed(e)));
    if (all.length > 1) { const act = all.filter(e => role(e) !== 'heading'); if (act.length) all = act; }
    // Links to one place are the same choice.
    if (all.length > 1 && !(all[0].href && all.every(e => e.href === all[0].href)))
      throw `${all.length} elements are named ${JSON.stringify(ref)}; use a ref: ` + all.slice(0, 8).map(e => `${id(e)} ${role(e)}`).join(', ') + (all.length > 8 ? ', …' : '');
    if (!all.length) throw `no ${field ? 'field' : 'element'} named ${JSON.stringify(ref)} on this page`;
    return all[0];
  };
  // innerText joins words that only the page's styles set apart, so spaces go where the eye sees them.
  const spaced = body => {
    let s = body?.innerText || '', from = 0, last = null, n = 0;
    const w = document.createTreeWalker(body || document, NodeFilter.SHOW_TEXT), r = document.createRange();
    const box = (t, end) => { r.selectNodeContents(t); const b = r.getClientRects(); return b[end ? b.length - 1 : 0]; };
    for (let t; n < 20000 && (t = w.nextNode()); n++) {
      if (!t.data.trim()) { if (last && t.data) last = null; continue; }
      if (last && !/\s$/.test(last.data) && !/^\s/.test(t.data)) {
        const a = box(last, true), b = box(t, false);
        if (a && b && b.left - a.right > 2 && b.top < a.bottom && b.bottom > a.top) {
          const l = last.data.trim().slice(-20), at = s.indexOf(l + t.data.trim().slice(0, 20), from);
          if (at >= 0) { s = s.slice(0, at + l.length) + ' ' + s.slice(at + l.length); from = at + l.length; }
        }
      }
      last = t;
    }
    return s;
  };
  // innerText leaves out what components keep in shadow roots, so pages made of them are read node by node.
  const within = function* (root) { for (const e of root.querySelectorAll('*')) { yield e; if (e.shadowRoot) yield* within(e.shadowRoot); } };
  const SKIP = 'script,style,noscript,template,svg,iframe,select,textarea', ASIDE = 'nav,footer,[role=navigation],[role=contentinfo],[role=dialog]';
  const composed = (top, main) => {
    let s = '', last = null;
    const r = document.createRange(), box = (t, end) => { r.selectNodeContents(t); const b = r.getClientRects(); return b[end ? b.length - 1 : 0]; };
    const line = () => { s = s.replace(/[ \t]+$/, ''); if (s && !s.endsWith('\n')) s += '\n'; };
    const read = n => {
      if (n.nodeType === 3) {
        const by = n.parentElement || n.parentNode.host;
        if (getComputedStyle(by).visibility !== 'visible') return;
        const t = n.data.replace(/\s+/g, ' ');
        if (t.trim() && last && !/(^|\s)$/.test(s) && !t.startsWith(' ')) {
          const a = box(last, true), b = box(n, false);
          if (a && b && b.left - a.right > 2 && b.top < a.bottom && b.bottom > a.top) s += ' ';
        }
        if (t.trim()) last = n;
        s += /(^|\s)$/.test(s) ? t.trimStart() : t;
        return;
      }
      if (n.nodeType !== 1 || n.matches(SKIP) || main && n !== top && n.matches(ASIDE)) return;
      if (n.tagName === 'BR') { s += '\n'; return; }
      const d = getComputedStyle(n).display;
      if (d === 'none') return;
      const block = !/^(inline|contents|ruby)/.test(d) && d !== 'table-cell', apart = /^(inline-|table-cell)/.test(d);
      if (block) line(); else if (apart && !/(^|\s)$/.test(s)) s += ' ';
      const kids = n.tagName === 'SLOT' && n.assignedNodes().length ? n.assignedNodes() : (n.shadowRoot || n).childNodes;
      for (const k of kids) read(k);
      if (/^(P|H[1-6])$/.test(n.tagName)) { line(); if (s) s += '\n'; } else if (block) line(); else if (apart && !/\s$/.test(s)) s += ' ';
    };
    read(top);
    return s;
  };
  const text = main => {
    const all = [...within(document)];
    if (!all.some(e => e.shadowRoot)) return spaced(main && longest(all, e => e.innerText) || document.body);
    return composed(main && longest(all, composed) || document.body, main);
  };
  const longest = (all, read) => all.filter(e => e.matches('article,main,[role=main]') && visible(e))
    .map(e => [e, read(e).trim().length]).filter(([, n]) => n).sort((a, b) => b[1] - a[1])[0]?.[0];
  const inside = (e, hit) => { for (let n = hit; n; n = n.parentNode || n.host) if (n === e) return true; return false; };
  // Whether the last click got to its element. Pages move things while the mouse is down.
  let aim = null;
  for (const type of ['mousedown', 'click']) addEventListener(type, ev => {
    const hit = ev.composedPath()[0];
    if (aim && (inside(aim.e, hit) || hit.closest?.('label')?.control === aim.e)) aim[type] = true;
  }, true);
  return {
    snap(all, find) {
      find = find.toLowerCase();
      const out = []; let more = 0;
      for (const e of walk(document)) {
        if (!visible(e)) continue;
        if (!all && !find && out.length >= 120) { more++; continue; }
        const nm = name(e); if (!nm && role(e) === 'heading') continue;
        const line = `${role(e)}${nm ? ' ' + JSON.stringify(nm) : ''}${state(e)}`;
        if (!line.toLowerCase().includes(find)) continue;
        if (!all && out.length >= 120) { more++; continue; }
        out.push(`${id(e)} ${line}`);
      }
      if (more) out.push(`… ${more} more: snap TEXT to search, or snap --all`);
      return out.join('\n');
    },
    // The page's lists. A list is an element with four or more like children that each hold a link.
    rows() {
      const line = s => clean(s, 160), junk = 'nav,footer,[role=navigation],[role=dialog],[role=contentinfo],[aria-hidden=true]';
      const price = /^(?:(?:[€$£]|EUR|USD)\s?\d[\d\s.,]*|\d[\d\s.,]*\s?(?:€|\$|£|kr|EUR|USD)(?:\s?\/\s?\S+)?)$/i;
      const time = /^(?:\d{1,2}[:.]\d{2}|\d+\s?(?:s|min|m|t|h|d|pv|vk|kk)|\d+ (?:second|minute|hour|day|week|month|year)s? ago|\d{1,2}\.\d{1,2}\.(?:\d{2,4})?|(?:eilen|tänään|yesterday|today)\b.{0,8})$/i;
      const seen = e => { if (!visible(e)) return false; const r = e.getBoundingClientRect(); return r.width > 2 && r.height > 2; };
      const links = [...document.querySelectorAll('a[href]')].filter(a => /^https?:$/.test(a.protocol) && !a.closest(junk));
      const groups = new Map();
      for (const a of links) {
        for (let e = a, d = 0; d < 9 && e.parentElement && e !== document.body; d++, e = e.parentElement) {
          const p = e.parentElement; let g = groups.get(p);
          if (g === undefined) {
            const kids = [...p.children].filter(c => c.tagName === e.tagName && (c.matches('a[href]') || c.querySelector('a[href]')) && c.textContent.trim().length > 15);
            groups.set(p, g = kids.length >= 4 ? { p, kids } : null);
          }
          if (g) break;
        }
      }
      const parse = (e, name) => {
        const own = e.matches('a[href]') ? [e] : [...e.querySelectorAll('a[href]')];
        const heads = [...e.querySelectorAll('h1,h2,h3,h4,h5,[role=heading]')].filter(h => line(h.innerText) && line(h.innerText) !== name);
        const head = heads[0] || own.reduce((a, b) => line(b.innerText).length > line(a?.innerText).length ? b : a, null);
        const title = line(head?.innerText); if (title.length < 4) return null;
        const a = head.closest('a[href]') || head.querySelector('a[href]') || own.find(a => a.origin + a.pathname !== location.origin + location.pathname) || own[0];
        if (!a || !/^https?:$/.test(a.protocol)) return null;
        const row = { title, url: a.href, price: '', time: '', more: [] };
        const w = document.createTreeWalker(e, NodeFilter.SHOW_TEXT);
        for (let t; (t = w.nextNode());) {
          const s = line(t.data).replace(/^[\s•·|,–-]+|[\s•·|,–-]+$/g, ''), p = t.parentElement;
          if (!s || head.contains(t) || title.includes(s) || p.closest('button,script,style,svg,time[hidden]') || !seen(p)) continue;
          if (!row.price && price.test(s)) row.price = s;
          else if (!row.time && time.test(s)) row.time = s;
          else if (row.more.length < 4 && s.length > 1 && !row.more.includes(s)) row.more.push(clean(s, 80));
        }
        return row;
      };
      const label = p => {
        const by = p.getAttribute('aria-label'); if (by) return line(by);
        for (let e = p, d = 0; e && d < 5; d++, e = e.parentElement) {
          for (let b = e.previousElementSibling, n = 0; b && n < 4; b = b.previousElementSibling, n++) {
            const h = b.matches('h1,h2,h3') ? b : b.querySelector('h1,h2,h3');
            if (h && line(h.innerText) && !b.querySelector('input,select,form') && !h.closest('a') && !h.querySelector('a')) return clean(h.innerText, 60);
          }
        }
        return '';
      };
      const used = new Set(), out = [];
      const add = (at, name, items) => {
        // In a table, a row with other cells than the first one tells more about the row above it.
        const cells = items[0].cells?.length, all = [];
        for (const e of items.filter(seen)) {
          const r = parse(e, name), up = all.at(-1);
          if (cells && e.cells.length !== cells && up) {
            const [first, ...rest] = clean(e.innerText, 200).split(/\s*[|·•]\s*/);
            up.more.push(...[first, ...rest].filter(s => s && s !== 'hide').slice(0, 4));
          } else if (r) all.push(r);
        }
        const rows = all.filter(r => r && !used.has(r.url) && used.add(r.url)).slice(0, 100);
        if (rows.length) out.push({ at, name, rows });
      };
      const found = [...groups.values()].filter(Boolean)
        .map(g => ({ ...g, size: g.kids.reduce((n, k) => n + Math.min(k.textContent.trim().length, 200), 0) }))
        .filter(g => g.size / g.kids.length >= 25).sort((a, b) => b.size - a.size);
      const kept = [];
      for (const g of found) if (kept.length < 8 && !kept.some(k => k.p.contains(g.p) || g.p.contains(k.p))) kept.push(g);
      for (const g of kept) add(g.p, label(g.p), g.kids);
      // Headlines that are not in any list, such as the main stories of a front page.
      const lone = links.filter(a => (a.closest('h1,h2,h3,h4') || a.querySelector('h1,h2,h3,h4')) && !kept.some(g => g.p.contains(a)));
      if (lone.length) add(lone[0], '', lone);
      out.sort((a, b) => a.at.compareDocumentPosition(b.at) & Node.DOCUMENT_POSITION_FOLLOWING ? -1 : 1);
      return out.map(({ name, rows }) => ({ name: name || clean(document.title, 60), rows }));
    },
    text(main) { return text(main).replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim(); },
    point(ref) {
      const e = get(ref); e.scrollIntoView({ block: 'center', inline: 'center', behavior: 'instant' });
      if (!visible(e)) throw `${ref} is not visible`;
      const r = [...e.getClientRects()].find(r => r.width && r.height) || e.getBoundingClientRect();
      const x = r.x + r.width / 2, y = r.y + r.height / 2;
      let hit = document.elementFromPoint(x, y);
      while (hit?.shadowRoot) { const h = hit.shadowRoot.elementFromPoint(x, y); if (!h || h === hit) break; hit = h; }
      const viaLabel = hit?.closest?.('label')?.control === e;
      if (hit && !inside(e, hit) && !viaLabel) throw `${ref} is covered by <${hit.tagName.toLowerCase()}> "${clean(hit.innerText, 40)}"`;
      aim = { e, x: r.x, y: r.y };
      return [x, y];
    },
    // False when the click missed and is worth another try. A press that opens or removes something is fine.
    landed() {
      const a = aim; aim = null;
      if (!a || a.click || !a.e.isConnected || !visible(a.e)) return true;
      const r = [...a.e.getClientRects()].find(r => r.width && r.height) || a.e.getBoundingClientRect();
      return !!a.mousedown && Math.abs(r.x - a.x) < 1 && Math.abs(r.y - a.y) < 1;
    },
    fill(ref, text) {
      const e = get(ref, true);
      if (e.disabled || e.readOnly) throw `${ref} can't be edited`;
      if (e.tagName === 'SELECT') {
        const o = [...e.options].find(o => clean(o.text) === text || o.value === text);
        if (!o) throw `no option ${JSON.stringify(text)}; options: ${[...e.options].slice(0, 20).map(o => clean(o.text, 30)).join(' | ')}`;
        e.value = o.value; for (const t of ['input', 'change']) e.dispatchEvent(new Event(t, { bubbles: true }));
        return 'done';
      }
      e.scrollIntoView({ block: 'center', behavior: 'instant' }); e.focus();
      if (e.select) e.select();
      else if (e.isContentEditable) getSelection().selectAllChildren(e);
      else throw `${ref} is not a text field`;
      return 'type';
    },
    has(text) { return (document.body?.innerText || '').toLowerCase().includes(text.toLowerCase()); },
  };
})();
