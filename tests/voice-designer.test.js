// Tests for the script of scripts/voice-designer.html (ADR-0022). Start them with: node --test tests/
'use strict';
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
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
    this.readOnly = false;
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
 * storage, or null for a browser that blocks it. `confirm` answers a question. The result has the elements (`$`) and the functions of the page.
 */
function openPage({ answer = () => new Response(''), stored = {}, limit, confirm } = {}) {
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
  const window = { confirm };
  const mode = { value: 'text' };
  const context = vm.createContext({
    Blob, FormData, Headers, clearTimeout, setTimeout, window, navigator: {},
    AbortSignal: { timeout: (ms) => AbortSignal.timeout(limit ?? ms) },
    Option: function Option(text, value) { return { text, value }; },
    URL: Object.assign(class extends URL {}, { createObjectURL: () => 'blob:x', revokeObjectURL() {} }),
    document: {
      getElementById: (id) => elements.get(id) ?? null,
      querySelector: (selector) => (selector.endsWith(':checked') ? mode : element(selector)),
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
    + 'updateEffect, lengthProblem, state, addTargets, '
    + 'selectTarget, selectTake, applyMode, exportVoice, copyUri';
  // The lookup of a global is slow in a vm context. As parameters, Math and Float32Array are fast.
  const page = vm.runInContext(`((Math, Float32Array) => {${SCRIPT}\nreturn { ${names} }; })(Math, Float32Array)`, context);
  return { ...page, mode, $: (id) => elements.get(id) };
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

const ERROR = `Error: These voices are missing. Add them to [voices] (for example "t_val_imga" = "skip"):
  t_val_imga/m (original): 120 files, for example a/b/1
  nord/f: 3 files, for example c/d/2`;

test('reads the voices of a mwpipe error, and names the ignored lines', () => {
  const page = openPage();
  page.$('missingText').value = ERROR;
  page.addTargets();
  assert.deepEqual([...page.state.targets].map((t) => t.name), ['t_val_imga/m']);
  assert.match(page.$('targetStatus').textContent, /^1 voices added\. 1 lines .*"nord\/f: 3 files/);
});

/** A page with the voices `names`, a sample of 4 s for the first voice, and a folder that records its files. */
function exportPage(names, options = {}) {
  const page = openPage(options);
  const files = {};
  page.$('missingText').value = names.join('\n');
  page.addTargets();
  const take = { id: 1, seed: 1, model: 'm', desc: 'a voice', text: 'Hello.', duration: 4, blob: blob(wav(tone(4))), target: names[0] };
  page.state.takes.push(take);
  page.selectTarget(page.state.targets.find((t) => t.name === names[0]));
  page.selectTake(take);
  page.state.dir = {
    name: 'designed',
    getFileHandle: async (name) => {
      if (name.endsWith(options.broken)) throw new Error('disk full');
      let data;
      return { createWritable: async () => ({ write: async (d) => { data = d; }, close: async () => { files[name] = data; }, abort: async () => {} }) };
    }
  };
  return { page, files };
}

test('exports the clip and its transcript', async () => {
  const { page, files } = exportPage(['dark elf/m']);
  await page.exportVoice();
  assert.deepEqual(Object.keys(files), ['dark-elf-m.wav', 'dark-elf-m.txt']);
  assert.equal(await files['dark-elf-m.txt'].text(), 'Hello.\n');
  assert.equal(page.state.target.exported, true);
});

test('writes no file if one of them fails', async () => {
  const { page, files } = exportPage(['nord/m'], { broken: '.txt' });
  await assert.rejects(page.exportVoice(), /disk full/);
  assert.deepEqual(files, {});
  assert.equal(page.state.target.exported, false);
});

for (const answer of [true, false]) {
  test(`asks before the export of a sample of a different voice: ${answer}`, async () => {
    const questions = [];
    const { page, files } = exportPage(['nord/m', 'orc/f'], { confirm: (q) => { questions.push(q); return answer; } });
    page.selectTarget(page.state.targets[1]);
    assert.match(page.$('selectedInfo').textContent, /you made this sample for nord\/m/);
    if (answer) await page.exportVoice();
    else await assert.rejects(page.exportVoice(), /did not export/);
    assert.equal(questions.length, 1);
    assert.deepEqual(Object.keys(files), answer ? ['orc-f.wav', 'orc-f.txt'] : []);
  });
}

test('refuses two voices with the same file name', async () => {
  const { page, files } = exportPage(['dark elf/m', 'dark-elf/m']);
  assert.match(page.$('targetStatus').textContent, /same file name.*dark elf\/m, dark-elf\/m|same file name.*dark-elf\/m, dark elf\/m/);
  await assert.rejects(page.exportVoice(), /cannot use one file for two names/);
  assert.deepEqual(files, {});
});

test('the profile name follows the voice, until the user writes a name', () => {
  const { page } = exportPage(['nord/m', 'orc/f']);
  assert.equal(page.$('profileName').value, 'nord/m');
  page.selectTarget(page.state.targets[1]);
  assert.equal(page.$('profileName').value, 'orc/f');
  page.$('profileName').value = 'mine';
  page.selectTarget(page.state.targets[0]);
  assert.equal(page.$('profileName').value, 'mine');
});

test('keeps the free description while the keywords are active', () => {
  const page = openPage();
  page.$('desc').value = 'a warm voice';
  page.mode.value = 'keywords';
  page.applyMode();
  assert.equal(page.$('desc').value, '');
  page.applyMode();
  page.mode.value = 'text';
  page.applyMode();
  assert.equal(page.$('desc').value, 'a warm voice');
});

test('tells the user if it cannot copy the reference', async () => {
  await assert.rejects(openPage().copyUri(), /did not copy/);
});

test('the page has no function that reads text as HTML or code', () => {
  assert.doesNotMatch(SCRIPT, /innerHTML|outerHTML|insertAdjacentHTML|document\.write|DOMParser|\beval\b|new Function/);
  assert.match(HTML, /Content-Security-Policy" content="default-src 'none';/);
});

test('removes the stored token when the user clears "Keep the token"', () => {
  const stored = { token: 'k' };
  const page = openPage({ stored });
  assert.equal(page.$('remember').checked, true);
  page.$('remember').checked = false;
  page.$('remember').onchange();
  assert.equal(stored.token, undefined);
});

for (const [url, token, removed] of [
  ['http://localhost:8080/', 'k', false], // the same server
  ['http://localhost:9090', 'k', true],
  ['https://localhost:8080', 'k', true],
  ['https://tts.example', 'k', true],
  ['https://tts.example', 'new', false] // the user entered the new token first
]) {
  test(`${removed ? 'removes' : 'keeps'} the token "${token}" after a change to ${url}`, () => {
    const stored = { token: 'k', baseUrl: 'http://localhost:8080' };
    const page = openPage({ stored });
    page.$('token').value = token;
    page.$('baseUrl').value = url;
    page.$('baseUrl').onchange();
    assert.equal(page.$('token').value, removed ? '' : token);
    assert.equal(stored.token, removed ? undefined : 'k');
    assert.equal(/removed the token/.test(page.$('tokenStatus').textContent), removed);
  });
}

for (const [baseUrl, exposed] of [
  ['http://localhost:8080', false], ['http://127.0.0.1:8080', false], ['http://[::1]:8080', false],
  ['https://tts.example', false], ['http://192.168.1.5:8080', true], ['http://localhost.example', true]
]) {
  test(`${exposed ? 'gives' : 'gives no'} warning about a token for ${baseUrl}`, () => {
    const page = openPage({ stored: { token: 'k', baseUrl } });
    assert.equal(/no encryption/.test(page.$('tokenStatus').textContent), exposed);
  });
}

for (const rate of [8000, 12000, 16000, 24000, 48000]) {
  test(`each effect is stable at ${rate} Hz`, () => {
    const page = openPage();
    const x = Float32Array.from({ length: rate }, (_, i) => 0.3 * Math.sin(1000 * i / rate) * Math.sin(3 * i / rate));
    for (const [key, { run }] of Object.entries(page.FX_PRESETS)) {
      const peak = run(x, rate).reduce((m, v) => Math.max(m, Math.abs(v)), 0); // NaN if a value is not a number
      assert.ok(peak < 5, `${key}: peak ${peak}`);
    }
  });
}

for (const [rate, low] of [[12000, true], [16000, false]]) {
  test(`${low ? 'gives' : 'gives no'} warning about an effect at ${rate} Hz`, async () => {
    const page = openPage();
    const data = wav(tone(1));
    data.writeUInt32LE(rate, 24);
    page.state.selected = { blob: blob(data), rate };
    page.$('fxPreset').value = 'golem';
    await page.updateEffect();
    assert.equal(/has only 12000 Hz/.test(page.$('fxStatus').textContent), low);
  });
}

// With an incorrect hash, the browser does not run the script, and no button of the page works.
test('the Content Security Policy has the hash of the script', () => {
  const hash = createHash('sha256').update(SCRIPT.replaceAll('\r\n', '\n')).digest('base64'); // as the HTML parser
  assert.equal(HTML.match(/script-src ([^;]*);/)[1], `'sha256-${hash}'`, `write 'sha256-${hash}' after script-src`);
});
