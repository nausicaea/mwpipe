// Tests for the script of scripts/voice-designer.html (ADR-0022). Start them with: node --test tests/
'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');
const vm = require('node:vm');

const HTML = fs.readFileSync(path.join(__dirname, '../scripts/voice-designer.html'), 'utf8');
const SCRIPT = HTML.match(/<script>([\s\S]*)<\/script>/)[1];
const RATE = 24000;

/** The parts of an HTML element that the page uses. */
class FakeElement {
  constructor(value = '') {
    Object.assign(this, { value, textContent: '', className: '', hidden: false, disabled: false, checked: false, options: [] });
    this.classList = { toggle() {} };
  }
  append(...items) { this.options.push(...items); }
  replaceChildren(...items) {
    this.options = items;
    this.value = items[0]?.value ?? '';
  }
  scrollIntoView() {}
}

/**
 * Run the script of the page. `answer(path, options)` gives the Response for each request. `stored` is the browser
 * storage, or null for a browser that blocks it. The result has the elements (`$`) and the functions of the page.
 */
function openPage({ answer = () => new Response(''), stored = {}, limit } = {}) {
  const elements = new Map();
  const element = (key) => elements.get(key) ?? elements.set(key, new FakeElement()).get(key);
  for (const [, id] of HTML.matchAll(/ id="(\w+)"/g)) element(id);
  element('baseUrl').value = 'http://localhost:8080';
  element('kwLang').value = 'en';
  const localStorage = {
    getItem: (key) => stored[key] ?? null,
    setItem: (key, value) => { stored[key] = value; },
    removeItem: (key) => { delete stored[key]; }
  };
  const window = {};
  const context = vm.createContext({
    Blob, FormData, Headers, clearTimeout, setTimeout, window, navigator: {},
    AbortSignal: { timeout: (ms) => AbortSignal.timeout(limit ?? ms) },
    Option: function Option(text, value) { return { text, value }; },
    URL: { createObjectURL: () => 'blob:x', revokeObjectURL() {} },
    document: {
      getElementById: (id) => elements.get(id) ?? null,
      querySelector: (selector) => (selector.endsWith(':checked') ? { value: 'text' } : element(selector)),
      querySelectorAll: () => [],
      createElement: () => new FakeElement()
    },
    fetch: async (url, options) => answer(url.replace('http://localhost:8080', ''), options)
  });
  Object.defineProperty(context, 'localStorage', {
    get() {
      if (stored === null) throw new Error('storage is blocked');
      return localStorage;
    }
  });
  const names = 'parseWav, cleanSample, decodeWav, encodeWav, applyEffect, FX_PRESETS, api, speech, connect, '
    + 'updateEffect, lengthProblem, state';
  // The lookup of a global is slow in a vm context. As parameters, Math and Float32Array are fast.
  const page = vm.runInContext(`((Math, Float32Array) => {${SCRIPT}\nreturn { ${names} }; })(Math, Float32Array)`, context);
  return { ...page, $: (id) => elements.get(id) };
}

const tone = (seconds, level = 0.3) => Array.from({ length: seconds * RATE }, (_, i) => level * Math.sin(i / 20));
const silence = (seconds) => new Array(seconds * RATE).fill(0);

/** A mono WAV file. `format` is pcm8, pcm16, pcm24, pcm32 or float32. `length` replaces the length of the data chunk. */
function wav(samples, { format = 'pcm16', length } = {}) {
  const bits = Number(format.match(/\d+/)[0]), bytes = bits / 8, size = samples.length * bytes;
  const out = Buffer.alloc(44 + size);
  out.write('RIFF', 0);
  out.writeUInt32LE(length === undefined ? 36 + size : 0xFFFFFFFF, 4);
  out.write('WAVEfmt ', 8);
  out.writeUInt32LE(16, 16);
  out.writeUInt16LE(format === 'float32' ? 3 : 1, 20);
  out.writeUInt16LE(1, 22);
  out.writeUInt32LE(RATE, 24);
  out.writeUInt32LE(RATE * bytes, 28);
  out.writeUInt16LE(bytes, 32);
  out.writeUInt16LE(bits, 34);
  out.write('data', 36);
  out.writeUInt32LE(length ?? size, 40);
  samples.forEach((v, i) => {
    const at = 44 + i * bytes;
    if (format === 'float32') out.writeFloatLE(v, at);
    else if (bits === 8) out.writeUInt8(Math.round(v * 127) + 128, at);
    else out.writeIntLE(Math.round(v * (2 ** (bits - 1) - 1)), at, bytes);
  });
  return out;
}

const blob = (data, type = 'audio/wav') => new Blob([data], { type });
const buffer = (data) => new Uint8Array(data).buffer;
const audio = (data, type = 'audio/wav') => new Response(data, { headers: { 'content-type': type } });
const near = (actual, expected, delta) =>
  assert.ok(Math.abs(actual - expected) <= delta, `${actual} is not ${expected} ± ${delta}`);

for (const format of ['pcm8', 'pcm16', 'pcm24', 'pcm32', 'float32']) {
  test(`reads ${format} samples`, () => {
    const { rate, x } = openPage().decodeWav(buffer(wav([0, 0.5, -0.5, 0.9], { format })));
    assert.equal(rate, RATE);
    [0, 0.5, -0.5, 0.9].forEach((v, i) => near(x[i], v, 0.01));
  });
}

test('writes a WAV file that it can read', async () => {
  const page = openPage();
  const { rate, x } = page.decodeWav(await page.encodeWav(RATE, [0, 0.5, -2]).arrayBuffer());
  assert.equal(rate, RATE);
  [0, 0.5, -1].forEach((v, i) => near(x[i], v, 0.001));
});

const GOOD = wav(tone(1));
const DAMAGED = [
  ['an HTML page', '<h1>Log in</h1>', /not a WAV file/],
  ['an empty answer', '', /not a WAV file/],
  ['a file that ends in the fmt chunk', GOOD.subarray(0, 24), /header is not complete/],
  ['a file that ends before the data chunk', GOOD.subarray(0, 36), /header is not complete/],
  ['a file without samples', GOOD.subarray(0, 44), /no audio/],
  ['a file with a part of one sample', GOOD.subarray(0, 45), /no audio/]
];
for (const [name, data, message] of DAMAGED) {
  test(`refuses ${name}`, async () => {
    const page = openPage({ answer: () => audio(data, 'text/x-test') });
    await assert.rejects(page.speech({}), (e) => message.test(e.message) && e.message.includes('text/x-test'));
  });
}

for (const [name, samples, message] of [
  ['silence', silence(1), /only silence/],
  ['samples that are not numbers', [...tone(1), NaN], /not numbers/]
]) {
  test(`refuses ${name}`, async () => {
    await assert.rejects(openPage().cleanSample(blob(wav(samples, { format: 'float32' }))), message);
  });
}

test('removes the silence and keeps a margin', async () => {
  const page = openPage();
  const clean = await page.cleanSample(blob(wav([...silence(2), ...tone(4), ...silence(1)])));
  near(clean.duration, 4.3, 0.05);
  near(clean.removed, 2.7, 0.05);
  assert.equal(clean.warning, null);
  near(page.decodeWav(await clean.blob.arrayBuffer()).x.length / RATE, clean.duration, 0.001);
});

// mwpipe refuses a WAV file with a length that is larger than the file.
for (const [name, length, warning] of [
  ['a streamed file', 0xFFFFFFFF, null],
  ['a streamed file (signed length)', 0x7FFFFFFF, null],
  ['a cut file', RATE * 2 * 10, /not complete/]
]) {
  test(`writes the correct lengths in the header of ${name}`, async () => {
    const clean = await openPage().cleanSample(blob(wav(tone(4), { length })));
    const data = Buffer.from(await clean.blob.arrayBuffer());
    assert.equal(data.readUInt32LE(4), data.length - 8);
    assert.equal(data.readUInt32LE(40), data.length - 44);
    assert.equal(clean.duration, 4);
    if (warning) assert.match(clean.warning, warning);
    else assert.equal(clean.warning, null);
  });
}

test('gives a warning about a WAV format that it cannot read', async () => {
  const data = wav(tone(1));
  data.writeUInt16LE(7, 20); // mu-law
  const page = openPage();
  const clean = await page.cleanSample(blob(data));
  assert.match(clean.warning, /cannot read the format/);
  assert.equal(clean.duration, null);
  assert.match(page.lengthProblem(clean), /cannot find the length/);
});

test('each effect gives audio of the same length with limited peaks', async () => {
  const page = openPage();
  for (const key of Object.keys(page.FX_PRESETS)) {
    const { x } = page.decodeWav(await (await page.applyEffect(blob(wav(tone(1))), key)).arrayBuffer());
    near(x.length / RATE, 1, 0.07);
    const peak = x.reduce((m, v) => Math.max(m, Math.abs(v)), 0);
    assert.ok(peak > 0.05 && peak < 0.8, `${key}: peak ${peak}`);
  }
});

test('no effect leaves no "busy" status', async () => {
  const page = openPage();
  page.$('fxStatus').textContent = 'Applying the effect…';
  await page.updateEffect();
  assert.equal(page.$('fxStatus').textContent, '');
});

test('stops if the server does not complete its answer', async () => {
  const answer = (_, { signal }) => new Promise((_, reject) => signal.addEventListener('abort', () => reject(signal.reason)));
  const alive = setTimeout(() => {}, 5000); // the timer of AbortSignal does not keep Node.js open
  await assert.rejects(openPage({ answer, limit: 10 }).api('/', 'text'), /did not complete its answer/);
  clearTimeout(alive);
});

for (const [name, body, message] of [
  ['the message of OpenAI', '{"error":{"message":"no model"}}', 'HTTP 500: no model'],
  ['an error text', '{"error":"no model"}', 'HTTP 500: no model'],
  ['an error object without a message', '{"error":{"code":5}}', 'HTTP 500: {"error":{"code":5}}'],
  ['a null', 'null', 'HTTP 500: null'],
  ['a text', 'no model', 'HTTP 500: no model']
]) {
  test(`shows an HTTP error with ${name}`, async () => {
    await assert.rejects(openPage({ answer: () => new Response(body, { status: 500 }) }).api('/', 'text'), { message });
  });
}

const models = (cloning) => (url) => (url === '/v1/models'
  ? Response.json({ data: [{ id: 'a-llm' }, { id: 'qwen3-tts-voicedesign' }] }) : cloning());

test('connects without notes', async () => {
  const page = openPage({ answer: models(() => Response.json(['a-llm'])) });
  await page.connect();
  assert.equal(page.$('connStatus').textContent, 'Connected. 2 models found.');
  assert.equal(page.$('designModel').value, 'qwen3-tts-voicedesign');
});

test('tells about a stored model that the server does not have, and about a refused endpoint', async () => {
  const answer = models(() => new Response('no', { status: 403 }));
  const page = openPage({ answer, stored: { designModel: 'gone' } });
  await page.connect();
  assert.equal(page.$('designModel').value, 'qwen3-tts-voicedesign');
  assert.match(page.$('connStatus').textContent, /shows all models.*403.*"gone".*not available/);
  assert.match(page.$('connStatus').className, /warn/);
});

for (const [name, body, message] of [
  ['HTML', '<h1>x</h1>', /is not JSON/], ['null', 'null', /no models/], ['data that is not a list', '{"data":{}}', /no models/]
]) {
  test(`does not connect to a server that answers ${name}`, async () => {
    await assert.rejects(openPage({ answer: () => new Response(body) }).connect(), message);
  });
}

for (const [targets, count] of [['null', 0], ['{}', 0], ['x', 0], ['[1, null, {"a": 1}, {"name": "nord/m"}]', 1]]) {
  test(`starts with the damaged stored list ${targets}`, () => {
    const page = openPage({ stored: { targets } });
    assert.equal(page.state.targets.length, count);
    assert.match(page.$('storeStatus').textContent, /damaged/);
  });
}

test('starts without the browser storage, and tells the user', () => {
  assert.match(openPage({ stored: null }).$('storeStatus').textContent, /does not keep/);
  assert.equal(openPage().$('storeStatus').textContent, '');
});
