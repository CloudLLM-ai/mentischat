// Run with node --test tests/world_me.mjs. In the World view, a `/me TEXT` body is drawn italic
// as "The Conductor TEXT" (for the operator) or "NAME TEXT" (for any other agent) in both the
// hall conversation log and the speech bubbles, with every string written via textContent.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

import { BubbleQueue, LINE_PX, maxBubbleLines } from '../src/dashboard_static/world/bubbles.js';
import { formatAction } from '../src/dashboard_static/world/commands.js';
import { CONDUCTOR, worldName } from '../src/dashboard_static/world/operator.js';

const viewSource = readFileSync(new URL('../src/dashboard_static/world/view.js', import.meta.url), 'utf8');
const worldCss = readFileSync(new URL('../src/dashboard_static/world/world.css', import.meta.url), 'utf8');

function makeDom() {
  const makeEl = (tag, props = {}, ...children) => {
    const classes = new Set();
    const attrs = new Map();
    const node = {
      tagName: tag.toUpperCase(),
      children: [],
      style: {},
      dataset: {},
      hidden: false,
      offsetWidth: 120,
      offsetHeight: 36,
      scrollHeight: 16,
      clientHeight: 16,
      _text: '',
      get textContent() { return this._text; },
      set textContent(v) { this._text = String(v); },
      get lastChild() { return this.children[this.children.length - 1]; },
      classList: {
        add(...cs) { for (const c of cs) if (c) classes.add(c); },
        remove(...cs) { for (const c of cs) classes.delete(c); },
        toggle(c, force) {
          const on = force === undefined ? !classes.has(c) : Boolean(force);
          if (on) classes.add(c); else classes.delete(c);
          return on;
        },
        contains(c) { return classes.has(c); },
      },
      setAttribute(k, v) { attrs.set(k, String(v)); },
      getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      addEventListener() {},
      matches: () => false,
      remove() { this.removed = true; },
      append(...nodes) { this.children.push(...nodes); },
    };
    for (const [k, v] of Object.entries(props || {})) {
      if (k === 'class') {
        for (const c of String(v).split(/\s+/)) if (c) classes.add(c);
      } else if (k === 'text') {
        node.textContent = v;
      } else {
        node.setAttribute(k, v);
      }
    }
    for (const child of children) if (child != null) node.children.push(child);
    return node;
  };
  const doc = { createTextNode: text => ({ nodeType: 3, textContent: String(text) }) };
  return { el: makeEl, doc };
}

const method = (source, name) => source.match(new RegExp(`\\n  ${name}\\(.*\\) \\{[\\s\\S]*?\\n  \\}\\n`))[0];
const queueMatch = viewSource.match(/class ActionBubbleQueue extends BubbleQueue \{[\s\S]*?\n\}\n/);

function makeView() {
  const { el, doc } = makeDom();
  const View = new Function(
    'el', 'document', 'lower', 'CONDUCTOR', 'worldName', 'formatAction', 'BubbleQueue',
    'paintAvatar', 'providerOf', 'clock', 'LINE_PX', 'maxBubbleLines', 'freeSpot', 'LEADER',
    `${queueMatch ? queueMatch[0] : ''}
    const Queue = ${queueMatch ? 'ActionBubbleQueue' : 'BubbleQueue'};
    return { Queue, Cls: class {
      ${method(viewSource, 'logLine')}
      ${method(viewSource, 'makeBubble')}
      ${method(viewSource, 'placeBubbles')}
    } };`,
  )(
    el, doc, s => String(s ?? '').toLowerCase(), CONDUCTOR, worldName, formatAction, BubbleQueue,
    () => {}, () => null, () => '12:00', LINE_PX, maxBubbleLines, (_p, _x, _w, _h, want) => want, 1,
  );
  const view = Object.assign(new View.Cls(), {
    world: { operator: 'Operator', agents: new Map() },
    dIndex: 0,
    scrubAt: null,
    reduced: true,
    bubbles: new View.Queue(),
    bubbleNodes: new Map(),
    dom: { bubbles: el('div'), canvas: { getBoundingClientRect: () => ({ left: 0, top: 0 }) } },
    scene: {
      size: { width: 800, height: 600 },
      figureTop: () => [0, 2, 0],
      project: () => ({ x: 400, y: 300 }),
    },
    opSprite: 0,
    op: { x: 0, z: 0 },
    spriteAt: [],
    spriteOf: new Map(),
    spritePos: () => [0, 0, 0],
    hallHalf: 10,
    panelRoom: () => ({ right: 0, bottom: 0 }),
    drawDialog() {},
  });
  return view;
}

test('World logLine draws /me bodies italic as The Conductor or agent name, keeping head and escaping text', () => {
  const view = makeView();

  const opLine = view.logLine({ from: 'Operator', body: '/me feels happy', verified: true, ts: '2027-01-02T12:00:00Z' }, 0);
  const opBody = opLine.children[1];
  const opHead = opBody.children[0];
  const opText = opBody.children[1];
  assert.equal(opHead.children[0].textContent, 'Conductor', 'head keeps Conductor label');
  assert.equal(opText.classList.contains('w3d-me'), true);
  assert.equal(opText.children[0].tagName, 'EM');
  assert.equal(opText.children[0].textContent, 'The Conductor feels happy');

  const agentLine = view.logLine({ from: 'Vega', body: '/me feels happy', verified: true, ts: '2027-01-02T12:01:00Z' }, 1);
  const agentText = agentLine.children[1].children[1];
  assert.equal(agentLine.children[1].children[0].children[0].textContent, 'Vega');
  assert.equal(agentText.classList.contains('w3d-me'), true);
  assert.equal(agentText.children[0].tagName, 'EM');
  assert.equal(agentText.children[0].textContent, 'Vega feels happy');

  // Unverified signature badge stays outside <em>, and HTML is never parsed.
  const bad = view.logLine({ from: 'Vega', body: '/me <img src=x onerror=alert(1)>', verified: false, ts: '2027-01-02T12:02:00Z' }, 2);
  const badText = bad.children[1].children[1];
  assert.equal(badText.children[0].classList.contains('w3d-unverified'), true);
  assert.equal(badText.children[1].tagName, 'EM');
  assert.equal(badText.children[1].textContent, 'Vega <img src=x onerror=alert(1)>');

  // Plain messages do not get w3d-me or <em>.
  const plain = view.logLine({ from: 'Vega', body: 'hello', verified: true, ts: '2027-01-02T12:03:00Z' }, 3);
  const plainText = plain.children[1].children[1];
  assert.equal(plainText.classList.contains('w3d-me'), false);
  assert.equal(plainText.children[0].textContent, 'hello');
});

test('World speech bubbles draw /me bodies italic as The Conductor or agent name without /me flicker', () => {
  const view = makeView();
  const opB = view.bubbles.push({ from: 'Operator', body: '/me feels happy', verified: true, operator: true }, 0);
  const vegaB = view.bubbles.push({ from: 'Vega', body: '/me feels happy', verified: true, operator: false }, 0);
  const plainB = view.bubbles.push({ from: 'Alpha', body: 'hello', verified: true, operator: false }, 0);
  const badB = view.bubbles.push({ from: 'Mallory', body: '/me forged', verified: false, operator: false }, 0);

  view.placeBubbles(1000);
  const opNode = view.bubbleNodes.get(opB.serial);
  assert.equal(opNode.classList.contains('w3d-me'), true);
  assert.equal(opNode.lastChild.textContent, 'The Conductor feels happy');

  const vegaNode = view.bubbleNodes.get(vegaB.serial);
  assert.equal(vegaNode.classList.contains('w3d-me'), true);
  assert.equal(vegaNode.lastChild.textContent, 'Vega feels happy');

  const plainNode = view.bubbleNodes.get(plainB.serial);
  assert.equal(plainNode.classList.contains('w3d-me'), false);
  assert.equal(plainNode.lastChild.textContent, 'hello');

  const badNode = view.bubbleNodes.get(badB.serial);
  assert.equal(badNode.classList.contains('w3d-me'), false);
  assert.equal(badNode.lastChild.textContent, '?');

  // While typing (reduced = false), never flickers raw "/me".
  view.reduced = false;
  view.bubbles.clear();
  view.bubbleNodes.clear();
  const typingB = view.bubbles.push({ from: 'Vega', body: '/me feels happy', verified: true, operator: false }, 100);
  view.placeBubbles(100);
  const typingNode = view.bubbleNodes.get(typingB.serial);
  assert.equal(typingNode.classList.contains('w3d-me'), true);
  assert.ok(!typingNode.lastChild.textContent.startsWith('/'), `typed text should not show /me: ${typingNode.lastChild.textContent}`);
  assert.ok('Vega feels happy'.startsWith(typingNode.lastChild.textContent));

  // Action detection runs on the raw body before BubbleQueue tidies whitespace, matching logLine.
  view.reduced = true;
  view.bubbles.clear();
  view.bubbleNodes.clear();
  const spacedB = view.bubbles.push({ from: 'Vega', body: '  /me waves', verified: true, operator: false }, 200);
  const newlineB = view.bubbles.push({ from: 'Vega', id: '42', body: '/me \nwaves', verified: true, operator: false }, 200);
  view.placeBubbles(1200);

  const spacedNode = view.bubbleNodes.get(spacedB.serial);
  assert.equal(spacedNode.classList.contains('w3d-me'), false, 'leading spaces before /me is not an action');
  assert.equal(spacedNode.lastChild.textContent, '/me waves');

  const newlineNode = view.bubbleNodes.get(newlineB.serial);
  assert.equal(newlineNode.classList.contains('w3d-me'), true, '/me followed by space and newline is an action');
  assert.equal(newlineNode.lastChild.textContent, 'Vega waves');

  // Completing the bubble with full raw text updates action state cleanly (and clears on bad sig).
  view.bubbles.complete({ from: 'Vega', id: '42', body: '/me \nwaves happily', verified: true });
  view.placeBubbles(1250);
  assert.equal(newlineNode.classList.contains('w3d-me'), true);
  assert.equal(newlineNode.lastChild.textContent, 'Vega waves happily');

  view.bubbles.complete({ from: 'Vega', id: '42', body: '/me \nwaves happily', verified: false });
  view.placeBubbles(1300);
  assert.equal(newlineNode.classList.contains('w3d-me'), false);
  assert.equal(newlineNode.lastChild.textContent, '?');

  assert.match(worldCss, /\.w3d-me\b[\s\S]*font-style:\s*italic/);
});
