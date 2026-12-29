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
    text() { return spaced(document.body).replace(/[ \t]+\n/g, '\n').replace(/\n{3,}/g, '\n\n').trim(); },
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
