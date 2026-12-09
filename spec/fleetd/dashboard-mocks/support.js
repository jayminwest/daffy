// A minimal renderer for the artboards in this directory, so a browser can
// show them from disk (`cargo xtask dash-shots`, or a browser started with
// --allow-file-access-from-files). Each artboard is a template inside
// <x-dc> plus a `class Component extends DCLogic` whose renderVals() gives
// the values; a `theme` value sets <html data-theme>, as fleetd does,
// for daffy.css (the dashboard's own). This file supports what the
// artboards use: {{path}} in text and attributes, <sc-for list as>,
// <sc-if value>, <helmet>, and <dc-import name> with attributes as props.
// It is not the design tool's runtime: it renders once, and the theme
// links do nothing.
(function () {
  'use strict';

  class DCLogic {
    constructor(props) {
      this.props = props;
      this.state = null;
    }
    setState() {}
  }

  // The text of a file next to this page. Synchronous, so the page is whole
  // when the browser takes its screenshot.
  function load(url) {
    const xhr = new XMLHttpRequest();
    xhr.open('GET', url, false);
    xhr.send();
    if (xhr.status !== 0 && xhr.status !== 200) throw new Error(url + ': ' + xhr.status);
    return xhr.responseText;
  }

  // An artboard's source: its template text, its component and its props.
  function parse(source) {
    const body = /<x-dc>([\s\S]*)<\/x-dc>/.exec(source);
    if (!body) throw new Error('no <x-dc> in the artboard');
    const doc = new DOMParser().parseFromString(source, 'text/html');
    const script = doc.querySelector('script[type="text/x-dc"]');
    if (!script) throw new Error('no <script type="text/x-dc"> in the artboard');
    const Component = new Function('DCLogic', script.textContent + '\nreturn Component;')(DCLogic);
    const props = {};
    const spec = JSON.parse(script.getAttribute('data-props') || '{}');
    for (const [k, v] of Object.entries(spec)) {
      if (!k.startsWith('$') && v && 'default' in v) props[k] = v.default;
    }
    return { template: body[1], Component, props };
  }

  // <sc-for> and <sc-if> as <template>, which the HTML parser keeps in place
  // inside a table (an unknown element there would be moved out of it).
  function fragment(template) {
    const t = document.createElement('template');
    t.innerHTML = template
      .replace(/<sc-(for|if)\b/g, '<template data-sc="$1"')
      .replace(/<\/sc-(for|if)>/g, '</template>');
    return t.content;
  }

  function value(expr, scope) {
    const e = expr.trim().replace(/^\{\{\s*|\s*\}\}$/g, '');
    if (e === 'true') return true;
    if (e === 'false') return false;
    if (/^-?\d+(\.\d+)?$/.test(e)) return Number(e);
    return e.split('.').reduce((v, k) => (v == null ? undefined : v[k]), scope);
  }

  function interpolate(text, scope) {
    return text.replace(/\{\{([^}]+)\}\}/g, (_, e) => {
      const v = value(e, scope);
      return v == null || typeof v === 'function' ? '' : String(v);
    });
  }

  function expand(parent, scope) {
    for (const node of Array.from(parent.childNodes)) {
      if (node.nodeType === Node.TEXT_NODE) {
        if (node.textContent.includes('{{')) node.textContent = interpolate(node.textContent, scope);
        continue;
      }
      if (node.nodeType !== Node.ELEMENT_NODE) continue;
      const sc = node.tagName === 'TEMPLATE' ? node.getAttribute('data-sc') : null;
      if (sc) {
        const out = document.createDocumentFragment();
        if (sc === 'for') {
          const as = node.getAttribute('as');
          for (const item of value(node.getAttribute('list'), scope) || []) {
            const copy = node.content.cloneNode(true);
            expand(copy, Object.assign({}, scope, { [as]: item }));
            out.appendChild(copy);
          }
        } else if (value(node.getAttribute('value'), scope)) {
          const copy = node.content.cloneNode(true);
          expand(copy, scope);
          out.appendChild(copy);
        }
        node.replaceWith(out);
        continue;
      }
      if (node.tagName === 'DC-IMPORT') {
        const props = {};
        for (const a of Array.from(node.attributes)) {
          if (a.name !== 'name' && !a.name.startsWith('hint-')) props[a.name] = a.value;
        }
        node.replaceWith(render(load(node.getAttribute('name') + '.dc.html'), props));
        continue;
      }
      for (const a of Array.from(node.attributes)) {
        const binding = a.value.includes('{{');
        if (a.name.startsWith('hint-') || (binding && a.name.startsWith('on'))) {
          node.removeAttribute(a.name);
        } else if (binding) {
          a.value = interpolate(a.value, scope);
        }
      }
      expand(node, scope);
    }
  }

  // One artboard, rendered: a fragment to put in the page.
  function render(source, extra) {
    const a = parse(source);
    const component = new a.Component(Object.assign(a.props, extra));
    const out = fragment(a.template);
    const vals = component.renderVals() || {};
    // daffy.css themes the page from <html data-theme>, as fleetd does.
    if (vals.theme) document.documentElement.setAttribute('data-theme', vals.theme);
    expand(out, vals);
    for (const helmet of Array.from(out.querySelectorAll('helmet'))) {
      document.head.append(...helmet.childNodes);
      helmet.remove();
    }
    return out;
  }

  document.addEventListener('DOMContentLoaded', () => {
    const root = document.querySelector('x-dc');
    try {
      root.replaceWith(render(load(location.href), {}));
    } catch (e) {
      const pre = document.createElement('pre');
      pre.textContent = 'support.js: ' + e;
      pre.style.cssText = 'color:#c00;font-size:16px;white-space:pre-wrap';
      document.body.prepend(pre);
    }
  });
})();
