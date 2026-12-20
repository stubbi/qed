// Follow a live run with the real site script, using the event stream and a small DOM fixture.
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import assert from 'node:assert/strict';

const source = readFileSync(new URL('../static/site.js', import.meta.url), 'utf8');

class Element {
  children = [];
  id = '';
  className = '';
  textContent = '';
  constructor(tag) { this.tag = tag; }
  setAttribute(name, value) { this[name] = value; }
  getAttribute(name) { return this[name]; }
  appendChild(child) { this.children.push(child); }
  insertBefore(child, next) {
    if (next === null) this.appendChild(child);
    else this.children.splice(this.children.indexOf(next), 0, child);
  }
  querySelectorAll(selector) {
    const matches = (e) => {
      if (selector.startsWith('#')) return e.id === selector.slice(1);
      if (selector.startsWith('.')) return e.className.split(' ').includes(selector.slice(1));
      if (selector === 'ol.steps') return e.tag === 'ol' && e.className === 'steps';
      if (selector === '[data-live-run]') return !!e['data-live-run'];
      return e.tag === selector;
    };
    return this.children.flatMap(e => [...(matches(e) ? [e] : []), ...e.querySelectorAll(selector)]);
  }
  querySelector(selector) { return this.querySelectorAll(selector)[0] || null; }
}

const document = new Element('document');
document.createElement = (tag) => new Element(tag);
document.getElementById = (id) => document.querySelector('#' + id);
document.addEventListener = () => {};
const run = new Element('article');
run.setAttribute('data-live-run', '/v/run/events');
document.appendChild(run);
const live = new Element('p');
live.id = 'run-live';
run.appendChild(live);
const count = new Element('span');
count.id = 'run-steps';
run.appendChild(count);
const list = new Element('ol');
list.className = 'steps';
run.appendChild(list);

const listeners = new Map();
class EventSource {
  addEventListener(type, listener) { listeners.set(type, listener); }
}
vm.runInNewContext(source, {document, window: {EventSource, addEventListener: () => {}}, EventSource, location: {hash: ''}});
function update(steps) {
  listeners.get('steps')({data: JSON.stringify({
    steps, total: steps.length, passed: steps.filter(s => s.status === 'passed').length
  })});
}

const fetchStep = {index: 1, name: 'Fetch: inputs', status: 'passed', class: 'acc', duration: '1s'};
const earlyKernel = {index: 4, name: 'Kernel: module', label: 'Lean kernel', status: 'running', class: 'run', duration: ''};
const lateExport = {index: 3, name: 'Export: solution', status: 'running', class: 'run', duration: ''};

update([fetchStep, earlyKernel]);
assert.deepEqual(list.children.map(e => e.id), ['step-1', 'step-4']);
const kernel = document.getElementById('step-4');
kernel.querySelector('details').open = true;

update([fetchStep, lateExport, {...earlyKernel, status: 'passed', class: 'acc', duration: '5s'}]);
assert.deepEqual(list.children.map(e => e.id), ['step-1', 'step-3', 'step-4']);
assert.equal(document.getElementById('step-4'), kernel, 'The existing row and its anchor stay the same');
assert.equal(kernel.querySelector('details').open, true, 'An open step stays open');
// A step is named by the label the stream sends, else by its name, as the page names it.
assert.equal(kernel.querySelector('.sname').textContent, 'Lean kernel');
assert.equal(kernel.querySelector('.sstatus').textContent, 'passed');
assert.equal(document.getElementById('step-3').querySelector('.sname').textContent, 'Export: solution');
assert.equal(document.getElementById('step-3').querySelector('.sstatus').textContent, 'running');
assert.equal(count.textContent, '2 of 3 steps passed');
