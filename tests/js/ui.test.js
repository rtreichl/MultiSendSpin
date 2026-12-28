const { test } = require('node:test');
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { existsSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync } = require('node:fs');
const { tmpdir } = require('node:os');
const { dirname, join } = require('node:path');
const { pathToFileURL } = require('node:url');
const { setTimeout: sleep } = require('node:timers/promises');
const { JSDOM } = require('jsdom');

const read = file => readFileSync(join(__dirname, '../../wwwroot', file), 'utf8');
const texts = name => JSON.parse(read(`translations/${name}.json`));
const flat = (part, path = '') => Object.entries(part).flatMap(([name, value]) =>
    typeof value === 'object' ? flat(value, `${path}${name}.`) : [[path + name, value]]);
const english = Object.fromEntries(flat(texts('en')));
const source = read('index.html');
const untranslated = new JSDOM(source).window.document;
const page = new JSDOM(source.replace(/\[\[([\w.]+)\]\]/g, (_, key) => english[key] ?? assert.fail(`${key} has no text`))).window.document;
untranslated.querySelectorAll('script[src]').forEach(script => script.remove());
const markup = untranslated.body.innerHTML;
const scripts = ['js/i18n.js', 'js/utils.js', 'js/wizard.js', 'js/app.js', 'js/setup-view.js'].map(read);

const serveTexts = async path => ({ ok: true, json: async () => texts(/translations\/(\w+)\.json$/.exec(path)[1]) });

async function loadUI(t, special) {
    // Compile the real inline handlers, but load scripts after startup events to skip network initialization.
    const { window } = new JSDOM(markup, { runScripts: 'dangerously', url: 'http://localhost/' });
    t.after(() => window.close());
    const { document } = window;
    await new Promise(resolve => document.addEventListener('DOMContentLoaded', resolve));
    window.bootstrap = { Modal: class { show() {} hide() {} } };
    document.fonts = new window.EventTarget();
    window.fetch = special ? async () => ({ ok: true, json: async () => special }) : serveTexts;
    for (const source of scripts) {
        const script = document.createElement('script');
        script.textContent = source;
        document.head.append(script);
    }
    await window.eval('textsReady');
    return window;
}

test('the page works without internet and behind a path prefix', () => {
    const files = [...page.querySelectorAll('link[href], script[src]')].map(e => e.getAttribute('href') ?? e.getAttribute('src'));
    const inStyles = files.filter(file => file.endsWith('.css') && existsSync(join(__dirname, '../../wwwroot', file)))
        // Every browser that can run the page takes the first format, woff2.
        .flatMap(file => [...read(file).matchAll(/url\(["']?([^"')]+\.woff2|https?:[^"')]+)/g)]
            .map(([, url]) => /^https?:/.test(url) ? url : join(dirname(file), url)));
    assert.ok(inStyles.length >= 10, 'the fonts are declared');
    for (const file of [...files, ...inStyles]) {
        assert.doesNotMatch(file, /^(https?:)?\//, 'Home Assistant serves the page under a prefix');
        assert.ok(existsSync(join(__dirname, '../../wwwroot', file)), `${file} is missing`);
    }
});

// What a screen reader says. A placeholder does not count, it is gone once something is typed.
const nameOf = control => [
    control.getAttribute('aria-label'),
    ...[...(control.labels ?? [])].map(label => label.textContent),
    control.matches('select') ? '' : control.textContent,
    control.title
].map(text => text?.trim()).find(Boolean);
const controls = root => [...root.querySelectorAll('button, select, input:not([type=hidden]), [role=button]')];
const nameless = root => controls(root).filter(control => !nameOf(control)).map(control => control.outerHTML.slice(0, 160));

const player = { name: 'Bad', device: 'one', state: 'Reconnecting', volume: 20, isMuted: false };

test('player details keep quotes in server metadata inside their attributes', async t => {
    const ui = await loadUI(t);
    ui.bootstrap.Modal.getOrCreateInstance = () => ({ show() {} });
    const title = 'Live "from the studio"';
    const artworkUrl = 'https://example.test/cover.jpg?label="live"';
    ui.eval(`players = { Bad: ${JSON.stringify({ ...player, currentTrack: { title, artist: title, album: title, artworkUrl } })} }`);
    await ui.showPlayerStats('Bad');
    const details = ui.document.getElementById('playerStatsBody');
    assert.equal(details.querySelector('.track-title').title, title);
    assert.equal(details.querySelector('.track-artist').title, title);
    assert.equal(details.querySelector('.track-album').title, title);
    assert.equal(details.querySelector('.now-playing-section img').src, new URL(artworkUrl).href);
});

const board = {
    boardId: 'HID:X', boardType: 'UsbHid', displayName: 'Amps', channelCount: 1, isConnected: true,
    triggers: [{ channel: 1, customSinkNames: ['Zone'], relayState: 'Off', onDelaySeconds: 0, offDelaySeconds: 60 }]
};
async function showEverything(t, special) {
    const ui = await loadUI(t, special);
    ui.bootstrap.Tooltip = class { static getInstance() {} };
    ui.fetch = async () => ({ ok: true, json: async () => ({}) });
    ui.eval(`
        players = { Bad: ${JSON.stringify(player)} };
        customSinks = { Zone: { name: 'Zone', type: 'Remap', state: 'Loaded', volume: 40 } };
        soundCards = [{ index: 3, name: 'alsa_card.one', description: 'USB Card', profiles: [{ name: 'a', isAvailable: true }, { name: 'b', isAvailable: true }], activeProfile: 'a', maxVolume: 80, isMuted: false }];
        soundCardDevices = [{ id: 'alsa_output.one.a', cardIndex: 3 }];
        customSinksList = [{ name: 'Zone' }, { name: 'Other' }];
        ftdiDevicesData = { libraryAvailable: true, count: 1 };
        triggersData = { enabled: true, totalChannels: 1, boards: [${JSON.stringify(board)}] };
        renderPlayers(); renderSinks(); renderSoundCards(); renderTriggers();
    `);
    return ui;
}

test('the setup wizard and player editor have a localized dialog name', () => {
    for (const language of ['en', 'de']) {
        const words = Object.fromEntries(flat(texts(language)));
        for (const [dialogId, textKey] of [['onboardingWizard', 'wizard.heading'], ['playerModal', 'players.add_title']]) {
            const dialog = untranslated.getElementById(dialogId);
            const label = untranslated.getElementById(dialog.getAttribute('aria-labelledby'));
            assert.ok(dialog.contains(label), `${dialogId} refers to its own heading`);
            const spoken = label.textContent.replace(/\[\[([\w.]+)\]\]/g, (_, key) => words[key]).trim();
            assert.equal(spoken, words[textKey]);
        }
    }
});

test('both wizard zone disclosures are keyboard-focusable buttons wired to their sections', async t => {
    const ui = await loadUI(t);
    const { document } = ui;
    ui.eval(read('lib/bootstrap/bootstrap.bundle.min.js'));
    document.getElementById('wizardContent').innerHTML = ui.eval('Wizard.renderSinks()');
    const wizard = document.getElementById('onboardingWizard');
    wizard.style.display = 'block';
    for (const target of ['combineSinkSection', 'remapSinkSection']) {
        const button = wizard.querySelector(`[aria-controls="${target}"]`);
        assert.ok(button instanceof ui.HTMLButtonElement, `${target} uses native Enter and Space activation`);
        assert.equal(button.type, 'button');
        assert.equal(button.getAttribute('aria-expanded'), 'false');
        button.focus();
        assert.equal(document.activeElement, button);
        const section = document.getElementById(target);
        const shown = new Promise(resolve => section.addEventListener('shown.bs.collapse', resolve, { once: true }));
        button.click();
        await shown;
        assert.equal(button.getAttribute('aria-expanded'), 'true');
        assert.ok(section.classList.contains('show'));
    }
});

test('the phone navigation can wrap the full set of translated links', () => {
    const stylesheet = page.createElement('style');
    stylesheet.textContent = read('css/style.css');
    page.head.appendChild(stylesheet);
    try {
        const mobile = [...stylesheet.sheet.cssRules].find(rule => rule.conditionText === '(max-width: 760px)');
        const nav = [...mobile.cssRules].find(rule => rule.selectorText === '.topbar nav');
        assert.equal(nav.style.getPropertyValue('flex-wrap'), 'wrap', 'German labels may need a second row at 320px');
        assert.equal(nav.style.getPropertyValue('min-width'), '0px', 'the nav fits its container instead of expanding to the width of all links');
        const german = Object.fromEntries(flat(texts('de')));
        assert.deepEqual([...untranslated.querySelectorAll('.topbar .nav-page')].map(link => link.textContent.replace(/\[\[([\w.]+)\]\]/g, (_, key) => german[key])),
            ['Player', 'Übersicht', 'Zonen', 'Relais', 'Einstellungen']);
    } finally {
        stylesheet.remove();
    }
});

const chromium = process.env.MSS_TEST_CHROMIUM;
test('German navigation fits a 320 CSS pixel viewport in Chromium', { skip: !chromium, timeout: 20000 }, async t => {
    const dir = mkdtempSync(join(tmpdir(), 'mss-nav-test-'));
    const profile = join(dir, 'profile');
    const german = Object.fromEntries(flat(texts('de')));
    const header = untranslated.querySelector('.topbar').outerHTML.replace(/\[\[([\w.]+)\]\]/g, (_, key) => german[key]);
    const fonts = read('lib/plex/plex.css').replace(/url\(([^)]+)\)/g, (_, name) => {
        const font = readFileSync(join(__dirname, '../../wwwroot/lib/plex', name));
        return `url(data:font/woff2;base64,${font.toString('base64')})`;
    });
    const frame = `<!doctype html><html lang="de"><style>${fonts}${read('lib/bootstrap/bootstrap.min.css')}${read('css/style.css')}</style>${header}`;
    const path = join(dir, 'navigation.html');
    writeFileSync(path, `<!doctype html><iframe width="320" height="320" srcdoc="${frame.replace(/&/g, '&amp;').replace(/"/g, '&quot;')}"></iframe>`);
    const browser = spawn(chromium, [
        '--headless=new', '--disable-gpu', '--no-first-run', '--disable-background-networking',
        `--user-data-dir=${profile}`, '--remote-debugging-port=0', pathToFileURL(path).href
    ], { stdio: 'ignore', windowsHide: true });
    let launchError, debuggerSocket;
    browser.on('error', error => { launchError = error; });
    t.after(async () => {
        if (debuggerSocket?.readyState === WebSocket.OPEN) {
            debuggerSocket.send(JSON.stringify({ id: 2, method: 'Browser.close' }));
            await sleep(250);
        }
        debuggerSocket?.close();
        browser.kill();
        rmSync(dir, { recursive: true, force: true, maxRetries: 3 });
    });
    let tab;
    for (let attempt = 0; attempt < 75 && !tab; attempt++) {
        if (launchError) throw launchError;
        try {
            const port = parseInt(readFileSync(join(profile, 'DevToolsActivePort'), 'utf8'), 10);
            const tabs = await (await fetch(`http://127.0.0.1:${port}/json/list`)).json();
            tab = tabs.find(candidate => candidate.type === 'page' && candidate.url.endsWith('/navigation.html'));
        } catch { /* The browser is still starting. */ }
        if (!tab) await sleep(100);
    }
    assert.ok(tab, 'Chromium opened the navigation fixture');
    debuggerSocket = new WebSocket(tab.webSocketDebuggerUrl);
    const result = await new Promise((resolve, reject) => {
        debuggerSocket.addEventListener('error', reject, { once: true });
        debuggerSocket.addEventListener('open', () => debuggerSocket.send(JSON.stringify({
            id: 1, method: 'Runtime.evaluate', params: {
                expression: `(async () => {
                    if (document.readyState !== 'complete') await new Promise(resolve => addEventListener('load', resolve, { once: true }));
                    const doc = document.querySelector('iframe').contentDocument;
                    await doc.fonts.ready;
                    return { width: doc.documentElement.clientWidth, scroll: doc.documentElement.scrollWidth,
                        right: Math.ceil(doc.querySelector('.nav-page:last-child').getBoundingClientRect().right) };
                })()`, awaitPromise: true, returnByValue: true
            }
        })), { once: true });
        debuggerSocket.addEventListener('message', event => resolve(JSON.parse(event.data)), { once: true });
    });
    const layout = result.result?.result.value;
    assert.ok(layout, JSON.stringify(result));
    assert.equal(layout.width, 320);
    assert.equal(layout.scroll, 320);
    assert.ok(layout.right <= 320, 'the full Settings link stays within the viewport');
});

test('the wizard reports rejected players and retries only unfinished work', async t => {
    const ui = await loadUI(t);
    const requests = [], notices = [];
    ui.showAlert = (message, kind) => notices.push([message, kind]);
    ui.refreshStatus = ui.refreshDevices = async () => {};
    let hidden = 0;
    ui.wizardModal = { hide: () => { hidden++; } };
    ui.eval(`
        Wizard.devices = [{ id: 'one', name: 'Room' }, { id: 'two', name: 'Room' }, { id: 'three', name: 'Other' }];
        Wizard.playersToCreate = [{ name: 'Room', device: 'one' }, { name: 'Room', device: 'two' }];
        Wizard.playerSelections.set('one', { checked: true, volume: 39 });
        Wizard.playerSelections.set('three', { checked: false, volume: 75 });
        Wizard.modal = wizardModal;
        Wizard.currentStep = Wizard.STEPS.length - 1;
        document.getElementById('onboardingWizard').style.display = 'block';
        Wizard.renderStep();
    `);
    let attempts = 0, persistence = 0;
    ui.fetch = async (path, options) => {
        requests.push([path, JSON.parse(options.body)]);
        if (path.endsWith('/create-players')) {
            attempts++;
            const result = attempts === 1
                ? { success: false, createdCount: 1, createdIndices: [1], failed: [{ name: 'Room', error: 'Output unavailable' }] }
                : { success: true, createdCount: 1, createdIndices: [0] };
            return { ok: true, json: async () => result };
        }
        return { ok: ++persistence === 2 };
    };
    const complete = () => ui.eval('Wizard.complete()');
    const error = ui.document.getElementById('wizardCompletionError');
    await complete();
    assert.equal(requests.length, 1, 'a rejected batch cannot mark setup complete');
    assert.equal(hidden, 0);
    assert.deepEqual(notices, []);
    assert.match(error.textContent, /Players created so far: 1/);
    assert.match(error.textContent, /Room: Output unavailable/);
    assert.equal(ui.document.activeElement, error);
    assert.equal(ui.document.getElementById('wizardPendingPlayers').textContent, 'Players to create: 1');

    ui.eval('Wizard.prevStep()');
    assert.equal(ui.eval('Wizard.STEPS[Wizard.currentStep].id'), 'players', 'Back skips the unconfigured relay step');
    assert.equal(ui.document.getElementById('volume-one').value, '39');
    assert.equal(ui.document.getElementById('create-player-two'), null, 'the successfully created player is left out');
    assert.equal(ui.document.getElementById('create-player-three').checked, false);
    ui.eval('Wizard.collectPlayersToCreate(); Wizard.currentStep = Wizard.STEPS.length - 1; Wizard.renderStep()');

    await complete();
    assert.deepEqual(requests[1][1].players.map(player => player.device), ['one']);
    assert.equal(requests[2][1].playersCreated, 2);
    assert.equal(hidden, 0, 'a failed completion request keeps the wizard open');
    assert.deepEqual(notices, []);

    await complete();
    assert.equal(attempts, 2, 'retrying completion does not recreate any players');
    assert.equal(hidden, 1);
    assert.deepEqual(notices, [['Setup complete. Players created: 2.', 'success']]);
});

test('the wizard can finish after the response for a saved player is lost', async t => {
    const ui = await loadUI(t);
    ui.showAlert = ui.console.error = () => {};
    ui.refreshStatus = ui.refreshDevices = async () => {};
    let hidden = 0;
    ui.wizardModal = { hide: () => { hidden++; } };
    ui.eval(`
        Wizard.playersToCreate = [{ name: 'Room', device: 'one' }];
        Wizard.modal = wizardModal;
        Wizard.currentStep = Wizard.STEPS.length - 1;
        Wizard.renderStep();
    `);

    const saved = new Map();
    const completions = [];
    ui.fetch = async (path, options) => {
        const request = JSON.parse(options.body);
        if (path.endsWith('/complete')) {
            completions.push(request.playersCreated);
            return { ok: true };
        }
        assert.ok(path.endsWith('/create-players'));
        const [player] = request.players;
        if (!saved.has(player.name)) {
            saved.set(player.name, player.requestId);
            throw new TypeError('Response lost after the save');
        }
        const replay = player.requestId && JSON.stringify(player.requestId) === JSON.stringify(saved.get(player.name));
        return { ok: true, json: async () => replay
            ? { success: true, createdIndices: [0] }
            : { success: false, createdIndices: [], failed: [{ name: player.name, error: 'Already exists' }] }
        };
    };

    await ui.eval('Wizard.complete()');
    assert.equal(saved.size, 1);
    assert.deepEqual(completions, []);
    assert.equal(hidden, 0);

    await ui.eval('Wizard.complete()');
    assert.deepEqual(completions, [1]);
    assert.equal(ui.eval("Wizard.createdDevices.has('one')"), true);
    assert.equal(ui.document.getElementById('wizardPendingPlayers').textContent, 'Players to create: 0');
    assert.equal(hidden, 1);
});

test('player refresh keeps keyboard focus and the pending slider value on the same player', async t => {
    const ui = await showEverything(t);
    const { document } = ui;
    const slider = document.querySelector('.volume-slider');
    slider.focus();
    slider.value = '31';
    ui.eval('volumeDebounceTimers.Bad = 1');
    ui.fetch = async () => ({ ok: true, json: async () => ({ players: [
        { ...player, name: 'Another room' }, { ...player, state: 'Playing' }
    ] }) });
    await ui.refreshStatus(true);
    assert.equal(document.activeElement.closest('.player-card').dataset.player, 'Bad');
    assert.ok(document.activeElement.matches('.volume-slider'));
    assert.equal(document.activeElement.value, '31');
    assert.equal(document.activeElement.nextElementSibling.textContent, '31%');
    assert.match(document.activeElement.closest('.player-card').textContent, /Playing/);

    ui.fetch = async () => ({ ok: true, json: async () => ({ players: [] }) });
    await ui.refreshStatus(true);
    assert.equal(document.activeElement.id, 'addPlayerButton');
});

test('player controls leave the tab order during an outage and are restored on recovery', async t => {
    const ui = await showEverything(t);
    const { document } = ui;
    const cardControls = () => [...document.querySelectorAll('.player-card button, .player-card input')];
    const slider = () => document.querySelector('.volume-slider');
    const banner = document.getElementById('reconnect-banner-text');
    ui.checkStartupAndRecover = async () => {};
    ui.console.error = () => {};
    let mutes = 0;
    ui.togglePlayerMute = () => { mutes++; };

    slider().focus();
    // SignalR can already be retrying while the cards still work over HTTP.
    ui.eval('startupComplete = true; serverAvailable = false');
    ui.fetch = async () => { throw new TypeError('Failed to fetch'); };
    await ui.refreshStatus();
    assert.equal(document.activeElement, banner, 'an unavailable player hands focus to the reconnect message');
    assert.ok(cardControls().every(control => control.matches(':disabled')));
    slider().focus();
    assert.equal(document.activeElement, banner);

    ui.renderPlayers();
    assert.ok(cardControls().every(control => control.matches(':disabled')), 'a refresh cannot bring back offline controls');
    document.querySelector('.card-mute-toggle').click();
    assert.equal(mutes, 0);
    assert.equal(document.getElementById('addPlayerButton').disabled, false, 'unrelated toolbar controls are unchanged');

    ui.fetch = async () => ({ ok: true, json: async () => ({ players: [player] }) });
    await ui.refreshStatus();
    assert.ok(cardControls().every(control => !control.disabled));
    assert.equal(document.activeElement.id, 'connection-status');
    slider().focus();
    assert.equal(document.activeElement, slider());
    document.querySelector('.card-mute-toggle').click();
    assert.equal(mutes, 1);
});

test('dismissing Add Player returns focus to the button that opened it', async t => {
    const ui = await loadUI(t);
    const { document } = ui;
    ui.eval(read('lib/bootstrap/bootstrap.bundle.min.js'));
    ui.fetch = async path => ({ ok: true, json: async () => path.endsWith('/devices') ? { devices: [] } : {} });
    const trigger = document.getElementById('addPlayerButton');
    const modal = document.getElementById('playerModal');
    const event = name => new Promise(resolve => modal.addEventListener(name, resolve, { once: true }));

    for (const dismiss of [
        () => modal.dispatchEvent(new ui.KeyboardEvent('keydown', { key: 'Escape', bubbles: true })),
        () => modal.querySelector('.modal-footer [data-bs-dismiss="modal"]').click()
    ]) {
        trigger.focus();
        const shown = event('shown.bs.modal');
        trigger.click();
        await shown;
        assert.ok(modal.contains(document.activeElement));
        const hidden = event('hidden.bs.modal');
        dismiss();
        await hidden;
        assert.equal(document.activeElement, trigger);
    }
});

test('an unplugged player output stays assigned when editing other settings', async t => {
    const ui = await showEverything(t);
    const { document } = ui;
    const requests = [];
    ui.showAlert = () => {};
    ui.bootstrap.Modal.getInstance = () => ({ hide() {} });
    ui.refreshStatus = async () => {};
    ui.fetch = async (path, options) => {
        if (options?.method === 'PUT') requests.push([path, JSON.parse(options.body)]);
        const answers = {
            './api/players/Bad': { ...player, startupVolume: 75, advertisedFormat: 'legacy-format' },
            './api/devices': { devices: [{ id: 'two', name: 'Other output' }] },
            './api/players/formats?device=one': { formats: [{ id: 'other-format', label: 'Other format' }], defaultFormatId: 'other-format' }
        };
        return { ok: true, json: async () => answers[path] ?? {} };
    };
    const output = document.getElementById('audioDevice');
    await ui.openEditPlayerModal('Bad');
    assert.equal(output.value, 'one');
    assert.equal(output.selectedOptions[0].textContent, 'one (disconnected)');
    await ui.refreshDevices();
    assert.equal(output.value, 'one', 'a device refresh also preserves the assignment');
    document.getElementById('serverUrl').value = 'ws://new-server:8927/sendspin';
    await ui.savePlayer();
    assert.deepEqual(requests[0], ['./api/players/Bad', { serverUrl: 'ws://new-server:8927/sendspin' }]);

    await ui.openEditPlayerModal('Bad');
    output.value = 'two';
    await ui.savePlayer();
    assert.equal(requests.filter(([path]) => path === './api/players/Bad')[1][1].device, 'two');
    await ui.openAddPlayerModal();
    assert.ok(![...output.options].some(option => option.value === 'one'), 'a missing output cannot be selected for a new player');
});

test('every control says what it is for', async t => {
    assert.deepEqual(nameless(page), []);
    const ui = await showEverything(t);
    for (const id of ['players-container', 'customSinksContainer', 'soundCardsContainer', 'triggersContainer']) {
        const part = ui.document.getElementById(id);
        assert.ok(controls(part).length > 0, id);
        assert.deepEqual(nameless(part), [], id);
    }
    const wizard = ui.document.createElement('div');
    wizard.innerHTML = ui.eval(`Wizard.devices = [{ id: 'one', name: 'USB Card', maxChannels: 2, defaultSampleRate: 48000 }]; Wizard.cards = soundCards; Wizard.customSinks = [{ id: 'Zone', name: 'Zone', type: 'Remap' }]; Wizard.renderCards() + Wizard.renderIdentify() + Wizard.renderSinks() + Wizard.renderPlayers()`);
    assert.ok(wizard.querySelector('#sink-tone-btn-Zone'));
    assert.deepEqual(nameless(wizard), []);
});

test('controls that appear once per player, zone or relay say which one they belong to', async t => {
    const { document } = await showEverything(t);
    const names = selector => [...document.querySelectorAll(selector)].map(nameOf);
    assert.deepEqual(names('#players-container input[type=range]'), ['Volume of Bad']);
    assert.deepEqual(names('#players-container [data-bs-toggle=dropdown]'), ['More actions for Bad']);
    assert.deepEqual(names('#players-container .card-mute-toggle'), ['Mute Bad']);
    assert.deepEqual(names('#customSinksContainer input[type=range]'), ['Volume of Zone']);
    assert.deepEqual(names('#customSinksContainer [data-bs-toggle=dropdown]'), ['More actions for Zone']);
    assert.deepEqual(names('.device-header-mute'), ['Mute USB Card']);
    assert.deepEqual(names('#triggersContainer [role=switch]'), ['Relay 1 always on']);
    assert.deepEqual(names('#triggersContainer .relay-switch button'), ['Turn relay 1 on', 'Turn relay 1 off']);
});

test('a board starts with its relays off or on, but never "as they are"', async t => {
    const ui = await showEverything(t);
    ui.eval(`triggersData.boards[0].startupBehavior = triggersData.boards[0].shutdownBehavior = 'NoChange'; renderTriggers();`);
    const chosen = id => [...ui.document.getElementById(id).options].map(option => option.value + (option.selected ? '*' : ''));
    // The program switches all relays off with NoChange, too.
    assert.deepEqual(chosen('startup-HID_X'), ['AllOff*', 'AllOn']);
    assert.deepEqual(chosen('shutdown-HID_X'), ['AllOff', 'AllOn', 'NoChange*']);
});

test('the mute button names what it does next', async t => {
    const ui = await showEverything(t);
    const button = ui.document.querySelector('.card-mute-toggle');
    await ui.setPlayerMute('Bad', true);
    assert.equal(nameOf(button), 'Unmute Bad');
    assert.equal(button.title, 'Unmute');
    const card = ui.document.querySelector('.device-header-mute');
    await ui.setSoundCardMute('alsa_card.one', true, 3);
    assert.equal(nameOf(card), 'Unmute USB Card');
});

test('every relay row says which relay it is and whether it is on', async t => {
    const ui = await showEverything(t);
    const row = () => ui.document.querySelector('.relay-row');
    assert.equal(row().getAttribute('aria-label'), 'Relay 1');
    assert.match(row().querySelector('.relay-state').textContent, /^Off$/);
    assert.deepEqual([...row().querySelectorAll('.relay-switch button')].map(button => button.textContent.trim()), ['On', 'Off']);
    assert.deepEqual([...row().querySelectorAll('input[type=number]')].map(input => input.labels[0].textContent.trim()), ['Turn on after (s)', 'Turn off after (s)']);
    const button = row().querySelector('.relay-switch button');
    button.focus();
    ui.updateChannelState('HID:X', 1, true);
    assert.match(row().querySelector('.relay-state').textContent, /^On$/);
    assert.equal(ui.document.activeElement.id, button.id, 'the keyboard stays where it was');
});

test('the relays page explains its two kinds of switches and marks relays without a zone', async t => {
    const ui = await showEverything(t);
    assert.match(ui.document.getElementById('triggersContainer').textContent, /On and Off .*Always on/);
    const unused = () => ui.document.querySelector('.relay-row').classList.contains('is-unused');
    ui.eval(`triggersData.boards[0].triggers[0].customSinkNames = ['Zone']; renderTriggers();`);
    assert.equal(unused(), false);
    ui.eval(`triggersData.boards[0].triggers[0].customSinkNames = []; renderTriggers();`);
    assert.equal(unused(), true);
    ui.eval(`triggersData.boards[0].triggers[0].isOverridden = true; renderTriggers();`);
    assert.equal(unused(), false, 'it waits for its delay after Always on');
});

test('a disconnected relay disables both manual switching controls and keeps its configuration editable', async t => {
    const ui = await showEverything(t);
    const { document } = ui;
    const override = () => document.getElementById('trigger-override-HID_X-1');
    const switchButtons = () => [...document.querySelectorAll('.relay-switch button')];
    const requests = [];
    ui.showAlert = () => {};
    ui.fetch = async (path, options) => {
        requests.push([path, JSON.parse(options.body)]);
        return { ok: true };
    };

    ui.eval('triggersData.boards[0].isConnected = false; renderTriggers()');
    assert.ok(switchButtons().every(control => control.disabled));
    assert.equal(override().disabled, true);
    override().click();
    assert.deepEqual(requests, []);
    assert.equal(document.getElementById('trigger-delay-HID_X-1').disabled, false);

    ui.eval('triggersData.boards[0].isConnected = true; renderTriggers()');
    assert.ok(switchButtons().every(control => !control.disabled));
    assert.equal(override().disabled, false);
    override().click();
    assert.deepEqual(requests, [['./api/triggers/boards/HID%3AX/1/override', { on: true }]]);

    ui.eval('triggersData.enabled = false; renderTriggers()');
    assert.equal(override().disabled, true, 'the master relay switch still controls availability');
});

test('line-in status survives player refresh, warns about microphones and is removed when collapsed', async t => {
    const { window } = new JSDOM(page.getElementById('playersView').outerHTML, { runScripts: 'outside-only' });
    t.after(() => window.close());
    const doc = window.document;
    window.fetch = async path => ({
        ok: true,
        json: async () => path.endsWith('/devices') ? [] : [{ name: '<b>Vinyl</b>', status: 'Allow in Music Assistant', pin: null, gesture: false }]
    });
    const lineIns = window.fetch;
    window.fetch = (path, options) => /translations/.test(path) ? serveTexts(path) : lineIns(path, options);
    // One call, because both share their constants.
    await window.eval(read('js/i18n.js') + read('js/line-ins.js') + 'textsReady');
    doc.getElementById('players-container').replaceChildren();
    const section = doc.getElementById('line-ins');
    section.open = true;
    await new Promise(resolve => section.addEventListener('toggle', resolve, { once: true }));
    await new Promise(resolve => setImmediate(resolve));
    const list = doc.getElementById('line-in-list');
    assert.match(list.textContent, /<b>Vinyl<\/b>: Allow in Music Assistant/);
    assert.match(section.textContent, /Connect unpaired with audio input/);
    assert.match(section.textContent, /not .*microphone/);
    assert.doesNotMatch(section.textContent, /PIN/);
    assert.equal(list.querySelector('b'), null);
    section.open = false;
    await new Promise(resolve => section.addEventListener('toggle', resolve, { once: true }));
    assert.equal(list.textContent, '');
});

test('a line-in can get another input, start by itself and pin a server key', async t => {
    const { window } = new JSDOM(page.getElementById('playersView').outerHTML, { runScripts: 'outside-only' });
    t.after(() => window.close());
    const doc = window.document;
    const changes = [];
    const lines = [
        { id: 'a', name: 'Vinyl', device: 'gone', status: 'Unknown server', autoStart: false, unknownServer: true },
        { id: 'b', name: 'Tape', device: 'two', status: 'Connection failed - retrying', autoStart: true, unknownServer: false }
    ];
    window.confirm = () => true;
    window.fetch = async (path, options) => {
        if (options.method !== 'GET') changes.push([options.method, path, JSON.parse(options.body)]);
        const devices = [{ id: 'one', description: 'Line' }, { id: 'two', description: 'Front' }];
        return { ok: true, json: async () => path.endsWith('/devices') ? devices : lines };
    };
    const serverId = Buffer.alloc(32, 1).toString('base64url');
    window.prompt = () => serverId;
    const lineIns = window.fetch;
    window.fetch = (path, options) => /translations/.test(path) ? serveTexts(path) : lineIns(path, options);
    // One call, because both share their constants.
    await window.eval(read('js/i18n.js') + read('js/line-ins.js') + 'textsReady');
    const section = doc.getElementById('line-ins');
    const settle = async () => { for (let i = 0; i < 5; i++) await new Promise(resolve => setImmediate(resolve)); };
    section.open = true;
    await new Promise(resolve => section.addEventListener('toggle', resolve, { once: true }));
    await settle();
    const [vinyl, tape] = doc.getElementById('line-in-list').children;
    const input = row => row.querySelector('select');
    assert.deepEqual([...input(tape).options].map(o => o.textContent), ['Line', 'Front']);
    assert.equal(input(tape).value, 'two');
    assert.match(input(vinyl).selectedOptions[0].textContent, /gone.*missing/);
    assert.equal(tape.querySelector('input[type=checkbox]').checked, true);
    const buttons = row => [...row.querySelectorAll('button')].map(b => b.textContent);
    assert.deepEqual([buttons(vinyl), buttons(tape)], [['Set server key', 'Delete'], ['Set server key', 'Delete']]);
    const standsOut = row => row.querySelector('button').classList.contains('btn-warning');
    assert.deepEqual([standsOut(vinyl), standsOut(tape)], [true, false]);

    input(vinyl).value = 'one';
    input(vinyl).onchange();
    vinyl.querySelector('input[type=checkbox]').click();
    vinyl.querySelector('button').click();
    await settle();
    doc.getElementById('line-in-name').value = 'CD';
    doc.getElementById('line-in-device').value = 'one';
    doc.getElementById('line-in-server-id').value = serverId;
    doc.getElementById('line-in-auto').checked = true;
    doc.getElementById('line-in-form').onsubmit({ preventDefault() {} });
    await settle();
    assert.deepEqual(changes, [
        ['PUT', './api/line-ins/a', { device: 'one' }],
        ['PUT', './api/line-ins/a', { autoStart: true }],
        ['PUT', './api/line-ins/a', { serverId }],
        ['POST', './api/line-ins', { name: 'CD', device: 'one', server: null, serverId, autoStart: true }]
    ]);
    assert.match(section.textContent, /records all the time/);
    section.open = false;
    await new Promise(resolve => section.addEventListener('toggle', resolve, { once: true }));
});

test('GPIO dialog rejects duplicate and empty lines and submits ordered active-low wiring', async t => {
    const ui = await loadUI(t);
    ui.showAddGpioBoardDialog();
    const lines = ui.document.getElementById('gpioLines');
    ui.document.getElementById('gpioPolarity').value = 'low';
    const requests = [];
    ui.fetch = async (_, options) => {
        requests.push(JSON.parse(options.body));
        return { ok: true, json: async () => ({}) };
    };
    ui.loadTriggers = async () => {};
    ui.showAlert = () => {};
    for (const value of ['17,17', '17,', '28', '27,17,22']) {
        lines.value = value;
        await ui.addGpioBoard();
    }
    assert.deepEqual(requests, [{ boardType: 'Gpio', displayName: null, gpio: { lines: [27, 17, 22], activeLow: true } }]);
});

test('only the dialog for a new board searches serial ports', async t => {
    const ui = await loadUI(t);
    const requests = [];
    ui.fetch = async path => {
        requests.push(path);
        return { ok: true, json: async () => ({ enabled: true, boards: [], sinks: [], devices: [], count: 0 }) };
    };
    const searches = () => requests.filter(path => path.includes('search=true'));
    await ui.loadTriggers();
    assert.ok(requests.includes('./api/triggers/devices/all'));
    assert.deepEqual(searches(), []);
    // Serial boards that are not set up are unknown here, so nothing found must not lock the switch.
    assert.equal(ui.document.getElementById('triggersEnabled').disabled, false);
    await ui.showAddBoardDialog();
    assert.deepEqual(searches(), ['./api/triggers/devices/all?search=true']);
});

test('new boards show their kind and odd channel counts', async t => {
    const ui = await loadUI(t);
    const board = (boardType, channelCount) => ({ boardId: boardType, boardType, channelCount, channelCountDetected: true, isPathBased: true });
    const requests = [];
    ui.fetch = async (path, options) => {
        requests.push(options?.body);
        return { ok: true, json: async () => ({ devices: [board('Modbus', 16), board('Lcus', 3), board('UsbHid', 4)] }) };
    };
    ui.loadTriggers = async () => {};
    ui.showAlert = () => {};
    await ui.showAddBoardDialog();
    const select = ui.document.getElementById('addBoardDeviceSelect');
    assert.deepEqual([...select.options].slice(1).map(o => o.textContent.split(' ')[0]), ['[Modbus]', '[LCUS]', '[HID]']);
    select.value = 'Lcus';
    select.onchange();
    await ui.addBoard();
    assert.equal(JSON.parse(requests.at(-1)).channelCount, 3);
});

test('FTDI boards with pins in order exist with 1, 2, 4 and 8 relays', async t => {
    const ui = await loadUI(t);
    const sent = [];
    ui.fetch = async (path, options) => {
        if (options?.body) sent.push(JSON.parse(options.body));
        return { ok: true, json: async () => ({ devices: [{ boardId: 'FTDI:1', boardType: 'Ftdi', channelCount: 8 }] }) };
    };
    ui.loadTriggers = async () => {};
    ui.showAlert = () => {};
    const model = ui.document.getElementById('addBoardFtdiModel');
    for (const [value, channelCount, pinsInOrder] of [
        ['Ro8', 8, false], ['Ro4', 4, false], ['Generic8', 8, true], ['Generic4', 4, true], ['Generic2', 2, true], ['Generic1', 1, true]
    ]) {
        await ui.showAddBoardDialog();
        const select = ui.document.getElementById('addBoardDeviceSelect');
        select.value = 'FTDI:1';
        select.onchange();
        model.value = value;
        assert.equal(model.value, value);
        await ui.addBoard();
        assert.deepEqual([sent.at(-1).channelCount, sent.at(-1).pinsInOrder], [channelCount, pinsInOrder], value);
        assert.equal(ui.ftdiModel({ channelCount, pinsInOrder }), value);
    }
});

test('long slugs leave room for channels and the first free ordinal', async t => {
    const { buildRemapSinkDefaults } = await loadUI(t);
    const taken = ['A'.repeat(94) + '_fl_fr', 'A'.repeat(92) + '_fl_fr_2'];
    const result = buildRemapSinkDefaults('A'.repeat(300), ['front-left', 'front-right'], taken);
    assert.equal(result.name, 'A'.repeat(92) + '_fl_fr_3');
});

test('only duplicate labels with a known card number get a suffix', async t => {
    const { makeCardDisambiguator } = await loadUI(t);
    const items = [['USB', 0], ['USB', null], ['HDMI', 2]];
    const label = makeCardDisambiguator(items, item => item[0], item => item[1]);
    assert.deepEqual(items.map(label), ['USB (card 0)', 'USB', 'HDMI']);
});

test('off delay clamps numeric input and falls back to the saved delay or 60', async t => {
    const { coerceOffDelay } = await loadUI(t);
    assert.equal(coerceOffDelay('45', 90), 45);
    assert.equal(coerceOffDelay('-1', 90), 0);
    assert.equal(coerceOffDelay('3601', 90), 3600);
    assert.equal(coerceOffDelay('', 0), 0);
    assert.equal(coerceOffDelay(null, 90), 90);
    assert.equal(coerceOffDelay('invalid', NaN), 60);
});

const device = { id: 'dac', name: 'USB DAC', cardIndex: 2, maxChannels: 8, defaultSampleRate: 48000 };
const duplicates = [device, { ...device, id: 'second', cardIndex: 5 }];
const surround = ['front-left', 'front-right', 'rear-left', 'rear-right', 'front-center', 'lfe', 'side-left', 'side-right'];

test('basic remaps require complete pairs in the actual multichannel map', async t => {
    const { basicRemapPairs } = await loadUI(t);
    const names = (channelMap, maxChannels = channelMap?.length) => Array.from(
        basicRemapPairs({ ...device, channelMap, maxChannels }, 'DAC', [], []), p => p.request.name);
    assert.deepEqual(names(surround), ['DAC_fl_fr', 'DAC_fc_lfe', 'DAC_rl_rr', 'DAC_sl_sr']);
    assert.deepEqual(names(surround.slice(0, 6)), ['DAC_fl_fr', 'DAC_fc_lfe', 'DAC_rl_rr']);
    assert.deepEqual(names(surround.slice(0, 2)), []);
    assert.deepEqual(names(null, 8), []);
    assert.deepEqual(names(['front-left', 'side-right', 'side-left', 'lfe'], 8), ['DAC_sl_sr']);
});

async function form(t, wizard, devices = [device], sinks = []) {
    const window = await loadUI(t);
    const byId = id => window.document.getElementById(id);
    // Classic scripts share lexical bindings (Wizard, devices, customSinks), not window properties.
    const Wizard = window.eval('Wizard');
    Wizard.devices = devices;
    Wizard.customSinks = sinks;
    window.eval(`
        devices = Wizard.devices;
        customSinks = Object.fromEntries(Wizard.customSinks.map(s => [s.name, s]));
    `);

    function open(editData) {
        if (wizard) byId('wizardContent').innerHTML = Wizard.renderSinks();
        else window.openRemapSinkModal(editData);
    }
    open();
    const ids = wizard ? {
        master: 'wizardRemapMaster', name: 'wizardRemapName', desc: 'wizardRemapDesc',
        left: 'wizardRemapLeft', right: 'wizardRemapRight', mono: 'wizardOutputModeMono', channel: 'wizardRemapMono'
    } : {
        master: 'remapMasterDevice', name: 'remapSinkName', desc: 'remapSinkDesc',
        left: 'leftChannel', right: 'rightChannel', mono: 'outputModeMono', channel: 'monoChannel'
    };
    const field = key => byId(ids[key]);
    function change(key, value) {
        const input = field(key);
        input.value = value;
        input.dispatchEvent(new window.Event(input.tagName === 'SELECT' ? 'change' : 'input', { bubbles: true }));
    }
    return { window, Wizard, byId, open, field, change };
}

for (const wizard of [false, true]) {
    const ui = wizard ? 'wizard' : 'dialog';

    test(`${ui}: skips existing pairs by master, keeps successes and retries only failures`, async t => {
        const channelMappings = [{ masterChannel: 'front-right' }, { masterChannel: 'front-left' }];
        const { byId, window, change } = await form(t, wizard, [{ ...device, channelMap: surround }], [
            { id: 'Office', name: 'Office', masterSink: 'dac', channelMappings, type: 'remap' },
            { id: 'USB_DAC_rl_rr', name: 'USB_DAC_rl_rr', masterSink: 'other', type: 'remap',
                channelMappings: [{ masterChannel: 'rear-left' }, { masterChannel: 'rear-right' }] }
        ]);
        const sent = [];
        window.refreshDevices = async () => {};
        window.fetch = async (url, options) => {
            assert.equal(url, './api/sinks/remap');
            sent.push(JSON.parse(options.body));
            return { ok: sent.length !== 1, json: async () => ({ message: 'busy' }) };
        };
        change('master', 'dac');
        const panel = byId(wizard ? 'wizardBasicRemaps' : 'basicRemaps');
        const inputs = panel.querySelectorAll('input');
        assert.ok(inputs[0].disabled);
        assert.match(panel.textContent, /Office \(already set up\)/);
        inputs[3].click();
        const button = panel.querySelector('button');
        await button.onclick();
        assert.deepEqual(sent.map(s => s.name), ['USB_DAC_fc_lfe', 'USB_DAC_rl_rr_2']);
        assert.ok(sent.every(s => s.remix === false && s.channels === 2 && s.masterSink === 'dac'));
        assert.deepEqual(sent[0].channelMappings, [
            { outputChannel: 'front-left', masterChannel: 'front-center' },
            { outputChannel: 'front-right', masterChannel: 'lfe' }
        ]);
        assert.match(panel.textContent, /Failed: USB_DAC_fc_lfe: busy/);
        await button.onclick();
        assert.equal(sent.length, 3);
        assert.equal(sent[2].name, 'USB_DAC_fc_lfe');
        assert.ok(button.disabled);
        change('master', 'dac');
        assert.equal(panel.querySelectorAll('input:disabled').length, 3);
    });

    test(`${ui}: waits for a master and follows both channel selectors`, async t => {
        const { field, change } = await form(t, wizard);
        change('master', '');
        assert.equal(field('name').value, '');
        assert.equal(field('desc').value, '');
        change('master', 'dac');
        assert.equal(field('name').value, 'USB_DAC_fl_fr');
        assert.equal(field('desc').value, 'USB DAC Front Left Front Right');
        change('left', 'rear-left');
        assert.equal(field('name').value, 'USB_DAC_rl_fr');
        change('right', 'rear-right');
        assert.equal(field('name').value, 'USB_DAC_rl_rr');
        assert.equal(field('desc').value, 'USB DAC Rear Left Rear Right');
    });

    test(`${ui}: preserves each edited field independently until reopened`, async t => {
        const { field, change, open } = await form(t, wizard);
        change('master', 'dac');
        change('name', 'Kitchen');
        change('left', 'rear-left');
        assert.equal(field('name').value, 'Kitchen');
        assert.equal(field('desc').value, 'USB DAC Rear Left Front Right');
        open();
        change('master', 'dac');
        change('desc', 'My speakers');
        change('right', 'rear-right');
        assert.equal(field('name').value, 'USB_DAC_fl_rr');
        assert.equal(field('desc').value, 'My speakers');
        open();
        change('master', 'dac');
        assert.equal(field('desc').value, 'USB DAC Front Left Front Right');
    });

    test(`${ui}: avoids existing sink names`, async t => {
        const sink = { id: 'USB_DAC_fl_fr', name: 'USB_DAC_fl_fr', type: 'remap' };
        const { field, change } = await form(t, wizard, [device], [sink]);
        change('master', 'dac');
        assert.equal(field('name').value, 'USB_DAC_fl_fr_2');
    });

    test(`${ui}: long labels keep a valid channel suffix within API limits`, async t => {
        const { field, change } = await form(t, wizard, [{ ...device, name: 'USB / DAC! '.repeat(30) }]);
        change('master', 'dac');
        assert.match(field('name').value, /^[a-zA-Z0-9_.-]{1,94}_fl_fr$/);
        assert.ok(field('desc').value.length > 0 && field('desc').value.length <= 200);
    });

    test(`${ui}: duplicate master labels carry card numbers into the name`, async t => {
        const { field, change } = await form(t, wizard, duplicates);
        change('master', 'second');
        assert.match(field('master').selectedOptions[0].text, /USB DAC \(card 5\)/);
        assert.equal(field('name').value, 'USB_DAC_card_5_fl_fr');
        assert.equal(field('desc').value, 'USB DAC (card 5) Front Left Front Right');
    });

    for (const mode of ['mono', 'stereo']) {
        test(`${ui}: submits ${mode} without remixing`, async t => {
            const { window, Wizard, field, change } = await form(t, wizard);
            change('master', 'dac');
            if (mode === 'mono') {
                field('mono').click();
                change('channel', 'rear-left');
                assert.equal(field('name').value, 'USB_DAC_rl');
                assert.equal(field('desc').value, 'USB DAC Rear Left');
            }
            const calls = [];
            window.fetch = async (url, options) => {
                calls.push({ url, ...options });
                return { ok: true, json: async () => ({}) };
            };
            window.refreshSinks = window.refreshDevices = window.showAlert = () => {};
            if (wizard) await Wizard.createRemapSink();
            else await window.createRemapSink();
            assert.equal(calls.length, 1);
            assert.equal(calls[0].url, './api/sinks/remap');
            assert.equal(calls[0].method, 'POST');
            const body = JSON.parse(calls[0].body);
            assert.equal(body.remix, false);
            assert.equal(body.channels, mode === 'mono' ? 1 : 2);
            assert.deepEqual(body.channelMappings.map(m => m.masterChannel),
                mode === 'mono' ? ['rear-left'] : ['front-left', 'front-right']);
        });
    }
}

test('dialog: editing keeps the disabled name and existing description', async t => {
    const { open, field, change } = await form(t, false);
    open({ name: 'Kitchen', description: 'Existing speakers', masterSink: 'dac' });
    change('right', 'rear-right');
    assert.equal(field('name').disabled, true);
    assert.equal(field('name').value, 'Kitchen');
    assert.equal(field('desc').value, 'Existing speakers');
});

test('wizard: combine and identify distinguish identical cards', async t => {
    const { Wizard, byId } = await form(t, true, duplicates);
    assert.equal(byId('wizard-combine-dac').labels[0].textContent.trim(), 'USB DAC (card 2)');
    byId('wizardContent').innerHTML = Wizard.renderIdentify();
    assert.equal(byId('device-row-second').querySelector('h6').textContent.trim(), 'USB DAC (card 5)');
});

// One 7.1 card split into two rooms, an amp behind each relay, and what can go wrong with it.
const CARD = 'alsa_output.usb-X.analog-surround-71';
const setup = () => ({
    version: '1.2.3',
    cards: [{ name: 'alsa_card.usb-X', index: 2, description: 'ICUSBAUDIO7D', activeProfile: 'output:analog-surround-71' }],
    devices: [
        { id: CARD, name: 'ICUSBAUDIO7D 7.1', cardIndex: 2, isDefault: true },
        { id: 'kueche', name: 'Küche', sinkType: 'Remap' },
        { id: 'bad', name: 'Bad', sinkType: 'Remap' }
    ],
    sinks: [
        { name: 'kueche', description: 'Küche', type: 'Remap', state: 'Loaded', masterSink: CARD, channelMappings: [{ outputChannel: 'mono', masterChannel: 'front-left' }] },
        { name: 'bad', description: 'Bad', type: 'Remap', state: 'Loaded', masterSink: CARD, channelMappings: [{ outputChannel: 'mono', masterChannel: 'lfe' }] }
    ],
    players: [
        { name: 'Küche', device: 'kueche', state: 'Playing', volume: 9 },
        { name: 'Bad', device: 'bad', state: 'Connected', volume: 20 }
    ],
    boards: [{
        boardId: 'FTDI:1', boardType: 'Ftdi', displayName: 'Relais', isConnected: true, channelCount: 4, usbPath: '1-1.2',
        triggers: [
            { channel: 1, customSinkNames: ['kueche'], relayState: 'On' },
            { channel: 2, customSinkNames: ['bad'], relayState: 'Off' },
            { channel: 3, customSinkNames: [], relayState: 'Off' },
            { channel: 4, customSinkNames: [], relayState: 'Off' }
        ]
    }]
});
async function graph(t, change = () => {}) {
    const ui = await loadUI(t);
    const data = setup();
    change(data);
    const { nodes, links } = JSON.parse(ui.eval(`JSON.stringify(buildSetup(${JSON.stringify(data)}))`));
    const title = id => nodes.find(node => node.id === id)?.title ?? `no box ${id}`;
    return {
        node: name => nodes.find(node => node.title === name),
        titles: column => nodes.filter(node => node.column === column).map(node => node.title),
        links: links.map(({ from, to, label, state }) => `${title(from)} -${label}-> ${title(to)}${state ? ` (${state})` : ''}`)
    };
}

test('the setup view follows the sound from the card to the amp', async t => {
    const g = await graph(t);
    assert.deepEqual([0, 1, 2, 3].map(g.titles), [
        ['MultiSendSpin'], ['ICUSBAUDIO7D', 'Relais'], ['Küche', 'Bad', 'Relay 1', 'Relay 2'], ['Amp Küche', 'Amp Bad']
    ]);
    assert.deepEqual(g.links, [
        'MultiSendSpin -USB-> ICUSBAUDIO7D (on)',
        'ICUSBAUDIO7D -Front L-> Küche (on)',
        'ICUSBAUDIO7D -LFE-> Bad',
        'MultiSendSpin -USB 1-1.2-> Relais (on)',
        'Relais -No. 1-> Relay 1 (on)',
        'Küche -Audio-> Amp Küche (on)',
        'Relay 1 -Power-> Amp Küche (on)',
        'Relais -No. 2-> Relay 2',
        'Bad -Audio-> Amp Bad',
        'Relay 2 -Power-> Amp Bad'
    ]);
    assert.deepEqual(g.node('Küche').players, [{ name: 'Küche', state: 'Playing' }]);
    assert.ok(g.node('Relais').details.includes('2 of 4 relays without an amp'));
});

// What a phone shows: the way of the sound for every output, then everything that is on no such way.
async function rooms(t, change = () => {}) {
    const ui = await loadUI(t);
    const data = setup();
    change(data);
    ui.eval(`renderSetup(buildSetup(${JSON.stringify(data)}))`);
    const text = node => [...node.children].map(part => part.textContent.trim().replace(/\s+/g, ' ')).join(' | ');
    return {
        ways: [...ui.document.querySelectorAll('.setup-room')].map(room => [...room.querySelectorAll('li')].map(text)),
        states: [...ui.document.querySelectorAll('.setup-room')].map(room => [...room.querySelectorAll('li')].map(step => step.className)),
        rest: [...ui.document.querySelectorAll('.setup-rest')].map(text)
    };
}

test('a phone shows the way of the sound room by room', async t => {
    const view = await rooms(t, data => data.cards.push({ name: 'alsa_card.spare', index: 9, description: 'Spare card', activeProfile: 'off', profiles: [] }));
    assert.deepEqual(view.ways, [
        ['ICUSBAUDIO7D | Front L', 'Küche | Küche: Playing', 'Amp Küche | Power on | Relay 1, Relais'],
        ['ICUSBAUDIO7D | LFE', 'Bad | Bad: Ready', 'Amp Bad | Power off | Relay 2, Relais']
    ]);
    assert.deepEqual(view.states, [['is-on', 'is-on', 'is-on'], ['', '', '']]);
    assert.deepEqual(view.rest.map(line => line.split(' | ')[0]), ['Relais', 'Spare card']);
    assert.match(view.rest[0], /2 of 4 relays without an amp/);
});

test('a phone shows what is missing, and relays that are on without an amp', async t => {
    const view = await rooms(t, data => {
        data.cards = [];
        data.devices = [];
        data.boards[0].triggers[2].relayState = 'On';
    });
    assert.equal(view.states[1][0], 'is-missing');
    assert.match(view.ways[1][0], /Not connected/);
    assert.ok(view.rest.some(line => line.startsWith('Relay 3 | On')), view.rest.join('\n'));
});

test('the setup view names the GPIO pin of a relay', async t => {
    const g = await graph(t, data => Object.assign(data.boards[0], { boardType: 'Gpio', usbPath: null, gpio: { lines: [17, 27, 22, 23], activeLow: true } }));
    assert.ok(g.links.includes('Relais -GPIO 27-> Relay 2'), g.links.join('\n'));
    assert.ok(g.links.includes('MultiSendSpin -GPIO-> Relais (on)'));
});

test('the setup view keeps an unplugged card and board in the picture', async t => {
    const g = await graph(t, data => {
        data.cards = [];
        data.devices = [];
        Object.assign(data.boards[0], { isConnected: false, errorMessage: 'Board is unplugged' });
        data.boards[0].triggers.forEach(trigger => { trigger.relayState = 'Unknown'; });
    });
    assert.equal(g.node(CARD).state, 'missing');
    assert.equal(g.node('Relais').state, 'missing');
    assert.ok(g.node('Relais').details.includes('Board is unplugged'));
    assert.ok(g.links.includes(`${CARD} -LFE-> Bad (missing)`), g.links.join('\n'));
    assert.ok(g.links.includes('Relais -No. 2-> Relay 2 (missing)'));
});

test('the setup view resolves combined outputs and survives a loop', async t => {
    const g = await graph(t, data => {
        data.sinks.push({ name: 'party', description: 'Party', type: 'Combine', state: 'Loaded', slaves: ['kueche', 'bad', 'loop'] });
        data.sinks.push({ name: 'loop', description: 'Loop', type: 'Combine', state: 'Loaded', slaves: ['party'] });
    });
    for (const link of ['ICUSBAUDIO7D -Front L, LFE-> Party', 'Party -Audio-> Amp Küche', 'Party -Audio-> Amp Bad']) {
        assert.ok(g.links.includes(link), g.links.join('\n'));
    }
});

test('the setup view shows every speaker of a combined output and sorts by card', async t => {
    const g = await graph(t, data => {
        data.cards.unshift({ name: 'alsa_card.usb-Y', index: 5, description: 'Modi', activeProfile: 'output:analog-stereo' });
        data.devices.push({ id: 'modi', name: 'Modi Stereo', cardIndex: 5 });
        data.sinks.unshift({ name: 'party', description: 'Party', type: 'Combine', state: 'Loaded', slaves: ['bad', 'modi'] });
        data.boards[0].triggers.reverse();
    });
    assert.deepEqual(g.titles(2).slice(0, 4), ['Modi Stereo', 'Küche', 'Bad', 'Party']);
    assert.deepEqual(g.titles(3), ['Speakers', 'Amp Küche', 'Amp Bad'], 'amps stand in the order of their outputs');
    assert.deepEqual(g.links.filter(link => link.startsWith('Party')), ['Party -Audio-> Amp Bad', 'Party -Audio-> Speakers']);
});

test('the setup view shows outputs without an amp relay, whole cards and shared relays', async t => {
    const g = await graph(t, data => {
        data.boards[0].triggers = [{ channel: 1, customSinkNames: ['kueche', 'bad'], relayState: 'Off', isOverridden: true }];
        data.players.push({ name: 'Garage', device: null, state: 'Stopped' });
        data.players.push({ name: 'Keller', device: 'gone', state: 'Error' });
    });
    assert.deepEqual(g.titles(3), ['Amp Küche, Bad', 'Speakers', 'Speakers']);
    assert.ok(g.links.includes('ICUSBAUDIO7D -All channels-> ICUSBAUDIO7D 7.1'), g.links.join('\n'));
    assert.deepEqual(g.node('ICUSBAUDIO7D 7.1').players.map(player => player.name), ['Garage'], 'without a device a player uses the default output');
    assert.equal(g.node('gone').state, 'missing');
    assert.ok(g.node('Relay 1').details.includes('Always on'));
});

test('the setup view leaves out hidden cards nobody uses and works without relays', async t => {
    const g = await graph(t, data => {
        data.boards = [];
        data.cards.push({ name: 'alsa_card.platform-hdmi', index: 0, description: 'HDMI', activeProfile: 'output:hdmi-stereo' });
        data.devices.push({ id: 'hdmi', name: 'HDMI', cardIndex: 0, hidden: true });
    });
    assert.deepEqual(g.titles(1), ['ICUSBAUDIO7D']);
    assert.deepEqual(g.titles(3), ['Speakers', 'Speakers']);
});

test('every entry of the navigation is a page with its own address', async t => {
    const ui = await loadUI(t);
    ui.scrollTo = () => {};
    const asked = [];
    ui.fetch = async url => { asked.push(url); return { ok: true, json: async () => ({ boards: [], sinks: [], cards: [], devices: [], players: [] }) }; };
    const { document } = ui;
    const settle = async () => { for (let i = 0; i < 8; i++) await new Promise(resolve => setImmediate(resolve)); };
    const shown = () => [...document.querySelectorAll('[id$=View]')].filter(view => !view.classList.contains('d-none')).map(view => view.id);
    const links = [...document.querySelectorAll('nav a')];
    assert.deepEqual(links.map(link => link.hash), ['#players', '#setup', '#zones', '#relays', '#settings']);
    for (const link of [...links, links[0]]) {
        ui.location.hash = link.hash;
        await new Promise(resolve => ui.addEventListener('hashchange', resolve, { once: true }));
        await settle();
        assert.deepEqual(shown(), [link.hash.slice(1) + 'View']);
        assert.deepEqual(links.filter(other => other.getAttribute('aria-current') === 'page'), [link]);
    }
    assert.ok(['./api/sinks', './api/triggers', './api/cards', './api/mqtt'].every(url => asked.includes(url)), asked.join());
    // The relays are only watched while their page is open.
    assert.equal(ui.eval('triggersRefreshInterval'), null);
    await ui.showPage('relays');
    assert.notEqual(ui.eval('triggersRefreshInterval'), null);
    await ui.showPage('logs');
    assert.deepEqual([...document.querySelectorAll('header [aria-current]')].map(link => link.hash), ['#logs']);
    assert.equal(ui.eval('triggersRefreshInterval'), null);
    ui.location.hash = '#nonsense';
    await new Promise(resolve => ui.addEventListener('hashchange', resolve, { once: true }));
    assert.deepEqual(shown(), ['playersView']);
});

test('light and dark can be chosen and stay chosen', async t => {
    const ui = await loadUI(t);
    const root = ui.document.documentElement;
    root.dataset.bsTheme = 'light';
    ui.toggleTheme();
    assert.equal(root.dataset.bsTheme, 'dark');
    assert.equal(ui.localStorage.getItem('multisendspin.theme'), 'dark');
    ui.toggleTheme();
    assert.equal(ui.localStorage.getItem('multisendspin.theme'), 'light');
    assert.match(source, /<head>[^]*localStorage[^]*multisendspin\.theme[^]*<\/head>/, 'the choice applies before anything is drawn');
});

test('a new name for a sound card is saved at once', async t => {
    const ui = await showEverything(t);
    const saved = [];
    ui.fetch = async (url, options) => { saved.push([url, options?.body]); return { ok: true, json: async () => ({}) }; };
    const field = ui.document.querySelector('.device-header-alias');
    assert.match(field.labels[0].textContent, /Own name/, 'a label that stays while typing');
    for (const name of ['Rack', '']) {
        field.value = name;
        await field.onchange();
        assert.deepEqual(saved.find(([url]) => url.endsWith('/alias')), ['./api/devices/alsa_output.one.a/alias', JSON.stringify({ alias: name || null })]);
        saved.length = 0;
    }
});

test('a zone says which channels of which sound card it plays on', async t => {
    const ui = await loadUI(t);
    ui.eval(`devices = [{ id: 'usb', name: 'USB Card' }]; customSinks = { bath: { name: 'bath', description: 'Bad', type: 'Remap', state: 'Loaded', masterSink: 'usb', channelMappings: [{ masterChannel: 'lfe', outputChannel: 'mono' }] } }; renderSinks();`);
    const zone = ui.document.getElementById('customSinksContainer');
    assert.equal(zone.querySelector('h2').textContent, 'Bad');
    assert.match(zone.textContent, /USB Card, channels: LFE/);
});

test('a player whose sound card is missing says what to do', async t => {
    const ui = await loadUI(t);
    ui.eval(`players = { Bad: ${JSON.stringify({ ...player, state: 'WaitingForDevice', errorMessage: 'sink x not found' })} }; renderPlayers();`);
    const text = ui.document.getElementById('players-container').textContent;
    assert.match(text, /Sound card missing/);
    assert.match(text, /Plug in the sound card or switch it on/);
    assert.doesNotMatch(text, /sink x/);
});

test('the setup view is a page of its own whose boxes open the other pages', async t => {
    const ui = await loadUI(t);
    const data = setup();
    const answers = { '': { version: '1.2.3' }, '/cards': { cards: data.cards }, '/devices': { devices: data.devices }, '/sinks': { sinks: data.sinks }, '/players': { players: data.players }, '/triggers': { enabled: true, boards: data.boards } };
    ui.fetch = async url => ({ ok: true, json: async () => answers[url.replace('./api', '')] });
    ui.eval('var opened = []; openEditPlayerModal = name => opened.push(name); ');
    ui.scrollTo = () => {};
    await ui.showPage('setup');
    const { document } = ui;
    assert.deepEqual(nameless(document.getElementById('setupView')), []);
    const button = text => [...document.querySelectorAll('#setupView button')].find(b => b.textContent.trim().startsWith(text));
    button('Bad: Ready').click();
    assert.equal(ui.eval('opened.join()'), 'Bad');
    const amp = [...document.querySelectorAll('.setup-node')].find(node => node.textContent.includes('Amp Bad'));
    assert.match(amp.textContent.replace(/\s+/g, ' '), /Audio from Bad.*Power from Relay 2/, 'the connections are there as text, too');
    // The boxes move when the font arrives after them.
    const lines = document.querySelector('.setup-lines');
    const drawn = lines.innerHTML;
    lines.innerHTML = '';
    document.fonts.dispatchEvent(new ui.Event('loadingdone'));
    assert.equal(lines.innerHTML, drawn);
    button('Relay 2').click();
    assert.equal(ui.location.hash, '#relays');
});

test('the setup view shows names as text', async t => {
    const ui = await loadUI(t);
    const evil = '<img src=x onerror=alert(1)>';
    const data = setup();
    data.players[0].name = data.sinks[0].description = data.boards[0].displayName = data.cards[0].description = evil;
    ui.eval(`renderSetup(buildSetup(${JSON.stringify(data)}))`);
    assert.equal(ui.document.querySelectorAll('#setupView img').length, 0);
    assert.ok(ui.document.getElementById('setupView').textContent.includes(evil));
});

test('the system settings show and save the connection to Home Assistant', async t => {
    const ui = await loadUI(t);
    const sent = [];
    let mqtt = { enabled: true, host: '10.0.0.2', port: 1883, username: 'mss', hasPassword: true, connected: false, errorMessage: 'The user name or password is wrong.' };
    ui.fetch = async (url, options) => {
        if (options) sent.push([url, JSON.parse(options.body)]);
        const answer = url === './api/mqtt' ? mqtt : { success: true, message: 'Restart players.', bufferSeconds: 30, playerCount: 1 };
        return { ok: true, json: async () => answer };
    };
    await ui.eval('loadSystemSettings()');
    const field = id => ui.document.getElementById(id);
    assert.equal(field('mqttEnabled').checked, true);
    assert.equal(field('mqttHost').value, '10.0.0.2');
    assert.equal(field('mqttPassword').value, '', 'the password never reaches the browser');
    assert.match(field('mqttPassword').placeholder, /unchanged/i);
    assert.match(field('mqttStatus').textContent, /password is wrong/);
    assert.deepEqual(nameless(field('settingsView')), []);

    field('mqttHost').value = '10.0.0.3';
    field('bufferSlider').value = 20;
    await ui.eval('saveMqtt()');
    const saved = () => sent.filter(([url]) => url === './api/mqtt').at(-1)[1];
    assert.deepEqual(saved(), { enabled: true, host: '10.0.0.3', port: 1883, username: 'mss' }, 'an untouched password is left out');
    assert.equal(field('mqttSaveMessage').textContent, 'Saved.');
    assert.ok(!sent.some(([url]) => url === './api/settings/buffer'), 'the button saves only what is above it');
    field('mqttHost').value = '10.0.0.4';
    sent.length = 0;
    await ui.eval('saveBuffer()');
    assert.deepEqual(sent, [['./api/settings/buffer', { bufferSeconds: 20 }]]);
    assert.equal(field('bufferSaveMessage').textContent, 'Restart players.');
    assert.equal(field('mqttSaveMessage').textContent, 'Saved.');
    await ui.eval('saveBuffer()');
    assert.equal(field('bufferSaveMessage').textContent, 'Saved.', 'the buffer is the same as before now');
    await ui.eval('saveMqtt()');
    sent.length = 0;
    await ui.eval('saveMqtt()');
    assert.deepEqual(sent, [], 'the broker may have been changed elsewhere since this page was loaded');

    field('mqttPassword').value = 'new';
    mqtt = { ...mqtt, connected: true, errorMessage: null };
    await ui.eval('saveMqtt()');
    assert.equal(saved().password, 'new');
    await ui.eval('showMqttStatus()');
    assert.match(field('mqttStatus').textContent, /^Connected/);
    assert.match(field('mqttStatus').className, /text-success/);
    mqtt = { ...mqtt, errorMessage: 'The MQTT broker rejected the subscriptions.' };
    await ui.eval('showMqttStatus()');
    assert.match(field('mqttStatus').textContent, /^Connected.*rejected the subscriptions/);
    assert.doesNotMatch(field('mqttStatus').className, /text-success/);
});

test('the system settings show why saving failed', async t => {
    const ui = await loadUI(t);
    ui.fetch = async (url, options) => options && url === './api/mqtt'
        ? { ok: false, json: async () => ({ success: false, message: 'Enter the address of the MQTT broker.' }) }
        : { ok: true, json: async () => ({ success: true, message: 'Saved.', bufferSeconds: 30, playerCount: 1, enabled: false, host: '', port: 1883, username: '' }) };
    await ui.eval('loadSystemSettings()');
    ui.document.getElementById('mqttEnabled').checked = true;
    await ui.eval('saveMqtt()');
    const message = ui.document.getElementById('mqttSaveMessage');
    assert.equal(message.textContent, 'Enter the address of the MQTT broker.');
    assert.match(message.className, /danger/);
});

// Requests wait until the test answers them, oldest first.
function heldRequests(ui) {
    const waiting = [];
    const sent = [];
    ui.fetch = (url, options) => {
        if (options) sent.push([url, JSON.parse(options.body)]);
        return options ? Promise.resolve({ ok: true, json: async () => ({ success: true }) })
            : new Promise(resolve => waiting.push([url, resolve]));
    };
    const answer = async (answers, ok = true) => {
        for (const [url, resolve] of waiting.splice(0)) resolve({ ok, json: async () => structuredClone(answers[url] ?? {}) });
        await new Promise(resolve => setTimeout(resolve, 5));
    };
    return { waiting, sent, answer };
}

test('the system settings cannot be saved before they are loaded', async t => {
    const ui = await loadUI(t);
    const { waiting, sent, answer } = heldRequests(ui);
    const field = id => ui.document.getElementById(id);
    const locked = () => field('mqttHost').matches(':disabled') && field('bufferSlider').matches(':disabled')
        && ['saveBuffer()', 'saveMqtt()'].every(save => ui.document.querySelector(`[onclick="${save}"]`).matches(':disabled'));
    const retry = () => ui.document.querySelector('#systemLoadError button');
    const answers = { './api/settings/buffer': { bufferSeconds: 10, playerCount: 1 }, './api/mqtt': { enabled: true, host: '10.0.0.2', port: 1883, username: 'mss', hasPassword: true } };
    const save = async () => { await ui.eval('saveBuffer()'); await ui.eval('saveMqtt()'); return sent.length; };

    assert.ok(locked(), 'nothing is loaded yet');
    ui.eval('void loadSystemSettings()');
    assert.equal(await save(), 0, 'the empty form must not replace the saved broker');
    await answer({}, false);
    assert.ok(locked(), 'loading failed');
    assert.equal(await save(), 0);
    assert.ok(!field('systemLoadError').classList.contains('d-none'));
    assert.ok(!retry().matches(':disabled'));
    retry().click();
    assert.ok(field('systemLoadError').classList.contains('d-none'), 'it tries again');
    await answer(answers);
    assert.ok(!locked());
    assert.equal(field('mqttHost').value, '10.0.0.2');

    // The page is opened again, twice, and the first answer comes last.
    ui.eval('void loadSystemSettings()');
    assert.ok(locked(), 'the values may be old');
    const late = waiting.splice(0);
    ui.eval('void loadSystemSettings()');
    await answer(answers);
    field('mqttHost').value = 'typed';
    waiting.push(...late);
    await answer(answers);
    assert.equal(field('mqttHost').value, 'typed');
    assert.ok(!locked());
});

const relayAnswers = sinks => ({
    './api/triggers': { enabled: true, boards: [{ ...board, triggers: [{ ...board.triggers[0], customSinkNames: sinks }] }] },
    './api/sinks': { sinks: [{ name: 'Zone' }, { name: 'Other' }] },
    './api/triggers/devices/all': { devices: [], count: 0 }
});

test('the relays cannot be changed before the page knows how they are set now', async t => {
    const ui = await loadUI(t);
    const { waiting, answer } = heldRequests(ui);
    t.after(() => ui.eval('PAGES.relays.close()'));
    const container = ui.document.getElementById('triggersContainer');
    const enabled = ui.document.getElementById('triggersEnabled');
    ui.scrollTo = () => {};
    ui.showPage('relays');
    await answer(relayAnswers(['Zone']));
    assert.ok(controls(container).length > 0);
    ui.showPage('players');
    await answer({});
    ui.showPage('relays');
    assert.equal(controls(container).length, 0, 'they are from the last visit');
    assert.match(container.textContent, /Loading/);
    assert.ok(enabled.disabled);
    const before = waiting.length;
    await ui.refreshTriggersState();
    assert.equal(waiting.length, before, 'it already asks');
    await answer({}, false);
    assert.equal(controls(container).length, 0, 'loading failed');
    assert.ok(enabled.disabled);
    ui.eval('void refreshTriggersState()');
    await answer(relayAnswers(['Other']));
    assert.match(container.querySelector('.chip').textContent, /Other/, 'it recovers by itself');
    assert.ok(!enabled.disabled);
});

test('a change to a relay sends only what was changed', async t => {
    const ui = await loadUI(t);
    const { sent, answer } = heldRequests(ui);
    ui.showAlert = () => {};
    ui.eval('void loadTriggers()');
    await answer(relayAnswers(['Zone']));
    const change = async (id, value) => {
        const input = ui.document.getElementById(id);
        input.value = value;
        input.dispatchEvent(new ui.Event('change'));
        await answer({});
        return [sent.at(-1)[1], input.value];
    };
    const url = './api/triggers/boards/HID%3AX/1';
    assert.deepEqual(await change('trigger-delay-HID_X-1', '30'), [{ channel: 1, offDelaySeconds: 30 }, '30']);
    assert.deepEqual(await change('trigger-delay-HID_X-1', ''), [{ channel: 1, offDelaySeconds: 30 }, '30'], 'empty means as before');
    assert.deepEqual(await change('trigger-on-delay-HID_X-1', '0.5'), [{ channel: 1, onDelaySeconds: 0.5 }, '0.5']);
    await ui.addTriggerSink('HID:X', 1, 'Other');
    assert.deepEqual(sent.at(-1), [url, { channel: 1, customSinkNames: ['Zone', 'Other'] }]);
    await ui.removeTriggerSink('HID:X', 1, 'Zone');
    assert.deepEqual(sent.at(-1), [url, { channel: 1, customSinkNames: ['Other'] }]);
    assert.equal(ui.document.querySelectorAll('.chip').length, 1);

    await Promise.all([ui.addTriggerSink('HID:X', 1, 'A'), ui.addTriggerSink('HID:X', 1, 'B')]);
    assert.deepEqual(sent.at(-1)[1].customSinkNames, ['Other', 'A', 'B'], 'the second click knows about the first');

    ui.eval(`Wizard.triggersEnabled = true; Wizard.triggerBoards = [${JSON.stringify(board)}]; Wizard.customSinks = [];`);
    await ui.eval(`Wizard.wizardAddTriggerSink('HID:X', 1, 'Other')`);
    assert.deepEqual(sent.at(-1), [url, { channel: 1, customSinkNames: ['Zone', 'Other'] }], 'the assistant leaves the delays alone');
});

// ---- Languages ----

const files = ['i18n', 'utils', 'wizard', 'app', 'line-ins', 'setup-view'].map(name => `js/${name}.js`);
const languages = readdirSync(join(__dirname, '../../wwwroot/translations')).map(file => file.replace('.json', ''));
const placeholders = text => (text.match(/\{\w+\}/g) ?? []).sort();

test('every text the page asks for exists, and none is left over', () => {
    const code = [source, ...files.slice(1).map(read)].join('\n');
    const asked = new Set([...code.matchAll(/\bth?\(\s*(?:[^'`()]*\? )?'([\w.]+)'(?: : '([\w.]+)')?|\[\[([\w.]+)\]\]/g)].flatMap(match => match.slice(1)).filter(Boolean));
    // Keys that end in a value of the server, such as players.state.Playing.
    const prefixes = [...code.matchAll(/\bth?\((?:'([\w.]+\.)'|`([\w.]+\.)\$)/g)].map(match => match[1] ?? match[2]).concat('server.');
    assert.deepEqual([...asked].filter(key => !(key in english) && !prefixes.includes(key)), [], 'missing in en.json');
    assert.deepEqual(Object.keys(english).filter(key => !code.includes(key) && !prefixes.some(prefix => key.startsWith(prefix))), [], 'never shown');
});

test('every language has all texts with the same placeholders', async t => {
    const ui = await loadUI(t);
    assert.deepEqual(Object.keys(ui.eval('LANGUAGES')).sort(), languages.sort(), 'the list in i18n.js names every file');
    for (const language of languages) {
        const other = Object.fromEntries(flat(texts(language)));
        assert.deepEqual(Object.keys(other).sort(), Object.keys(english).sort(), language);
        for (const key in english) assert.deepEqual(placeholders(other[key]), placeholders(english[key]), `${language}: ${key}`);
    }
});

test('no visible text is written into the code', async t => {
    // Every text of this language stands in brackets, the values that fill it do not.
    const marked = part => Object.fromEntries(Object.entries(part).map(([name, value]) =>
        [name, typeof value === 'object' ? marked(value) : `⟦${value.replace(/\{\w+\}/g, '⟧$&⟦')}⟧`]));
    const ui = await showEverything(t, marked(texts('en')));
    const { document } = ui;
    const problem = 'The relay board is not plugged in.';
    ui.eval(`
        serverPatterns = buildServerPatterns(${JSON.stringify(texts('en').server)});
        players.Bad.errorMessage = '${problem}';
        triggersData.boards[0].errorMessage = '${problem}';
        soundCards[0].profiles[0].sinks = 1; soundCards[0].profiles[1].sources = 2;
        customSinks.All = { name: 'All', type: 'Combine', state: 'Error', slaves: ['one'], errorMessage: '${problem}' };
        players.Hall = { ...players.Bad, name: 'Hall', state: 'WaitingForDevice', isClockSynced: true };
        triggersData.boards.push({ ...triggersData.boards[0], boardId: 'V', boardType: 'Virtual' }, { ...triggersData.boards[0], boardId: 'G', boardType: 'Gpio', gpio: { lines: [5], activeLow: true } });
        renderPlayers(); renderSinks(); renderSoundCards(); renderTriggers();
        Wizard.devices = [{ id: 'one', name: 'USB Card', maxChannels: 8, defaultSampleRate: 48000 }]; Wizard.cards = soundCards;
        Wizard.customSinks = [{ id: 'Zone', name: 'Zone', type: 'remap' }]; Wizard.triggerBoards = triggersData.boards;
        document.getElementById('wizardContent').innerHTML = ['Welcome', 'Cards', 'Identify', 'Sinks', 'Players', 'Triggers', 'Complete']
            .map(step => Wizard['render' + step]()).join('');
    `);
    // Names from the example data, units and code.
    const data = setup();
    Object.assign(data.boards[0], { isConnected: false, errorMessage: problem });
    ui.fetch = async url => ({ ok: true, json: async () => ({ '': { version: '1' }, '/cards': data, '/devices': data, '/sinks': data, '/players': data, '/triggers': data })[url.replace('./api', '')] });
    await ui.eval('showPage("setup")');
    assert.ok(document.querySelector('.setup-node'));
    const known = /(?<![A-Za-z_])(USB Card|Usb card|alsa_output\.one\.a|kitchen_dining|surround_rear|s|Bad|Hall|Zone|All|Other|Amps|one|HID:X|HID|FLAC|HDMI|USB|MB|kHz|ms|V|G|gpiochipN|device|dev|[ab]|wss?|server|port|sendspin|MultiSendSpin|ICUSBAUDIO7D|output:analog-surround-71|Küche)(?![A-Za-z_])/g;
    const left = new Set();
    const check = text => {
        const rest = text.replace(/⟦[^⟦⟧]*⟧/g, ' ').replace(known, '');
        if (/\p{L}/u.test(rest)) left.add(text.trim().replace(/\s+/g, ' '));
    };
    const walker = document.createTreeWalker(document.body, 5);
    for (let node = walker.nextNode(); node; node = walker.nextNode()) {
        if (node.nodeType === 3) check(node.data);
        else for (const name of ['title', 'aria-label', 'placeholder', 'alt', 'data-bs-title', 'data-label']) check(node.getAttribute(name) ?? '');
    }
    assert.deepEqual([...left], []);
    for (const file of files) {
        const literals = read(file).match(/(showAlert\(|showConfirm\(|showPrompt\(|(textContent|title|placeholder|innerText) = |throw new Error\()\s*(['"`])[^'"`]*\p{L}{3}[^'"`]*/gu) ?? [];
        assert.deepEqual(literals.filter(literal => !/\$\{|Failed to fetch|No texts/.test(literal)), [], file);
        const inHtml = read(file).replace(/\/\/.*|\$\{[^{}]*\}/g, '').match(/<\w+[^<>\n]*>\s*\p{L}[\p{L} ,.:]{3,}(?=[.<])/gu) ?? [];
        assert.deepEqual(inHtml, [], file);
    }
});

test('the page follows the browser language and the choice in the settings', async t => {
    const start = async (languages, chosen) => {
        const { window } = new JSDOM('<html class="without-texts"><body>[[common.cancel]]<p title="[[common.close]]"></p></body></html>', { runScripts: 'outside-only', url: 'http://localhost/' });
        t.after(() => window.close());
        Object.defineProperty(window.navigator, 'languages', { value: languages });
        if (chosen) window.localStorage.setItem('multisendspin.language', chosen);
        const asked = [];
        window.fetch = async path => { asked.push(path); return serveTexts(path); };
        await window.eval(read('js/i18n.js') + 'textsReady');
        assert.equal(window.document.documentElement.className, '');
        assert.doesNotMatch(window.document.body.innerHTML, /\[\[/);
        assert.ok(asked.every(path => path.startsWith('./')), 'Home Assistant serves the page under a prefix');
        return window.document.documentElement.lang;
    };
    assert.equal(await start(['xx', 'en-GB']), 'en');
    assert.equal(await start(['xx']), 'en');
    assert.equal(await start(['en'], 'gone'), 'en');
    assert.equal(await start(['de-AT', 'en']), 'de');
    assert.equal(await start(['en'], 'de'), 'de');
    assert.equal(await start(['de'], 'en'), 'en');
});

test('the language can be chosen in the settings', async t => {
    const ui = await loadUI(t);
    ui.eval('var reloads = 0; reloadPage = () => reloads++; fillLanguages();');
    const select = ui.document.getElementById('language');
    assert.deepEqual([...select.options].map(option => option.value), ['', ...Object.keys(ui.eval('LANGUAGES'))]);
    assert.ok([...select.options].some(option => option.textContent === 'Deutsch'), 'every language is named in itself');
    assert.equal(select.value, '');
    for (const [choice, stored] of [['de', 'de'], ['', null]]) {
        select.value = choice;
        select.onchange();
        assert.equal(ui.localStorage.getItem('multisendspin.language'), stored);
    }
    assert.equal(ui.eval('reloads'), 2);
});

test('a failure says why, in the chosen language', async t => {
    const ui = await loadUI(t);
    ui.eval(`texts = ${JSON.stringify(texts('de'))}`);
    ui.bootstrap.Toast = class { show() {} };
    const refuse = message => async () => ({ ok: false, status: 409, json: async () => ({ success: false, message }), text: async () => JSON.stringify({ message }) });
    const alert = async call => {
        ui.document.getElementById('toast-container').replaceChildren();
        await ui.eval(call);
        return ui.document.querySelector('.toast-body')?.textContent.trim();
    };
    ui.showConfirm = async () => true;
    ui.console.error = () => {};
    for (const call of ['restartPlayer("Bad")', 'deletePlayer("Bad")', 'stopPlayer("Bad")', 'setVolume("Bad", 5)', 'setDelay("Bad", 5)', 'togglePlayerMute("Bad")', 'deleteSink("Bad")']) {
        ui.eval(`players = { Bad: ${JSON.stringify(player)} }`);
        ui.fetch = refuse('A sound card is required.');
        assert.match(await alert(call), new RegExp(ui.serverText('A sound card is required.')), call);
        ui.fetch = async () => { throw new TypeError('Failed to fetch'); };
        assert.match(await alert(call), /MultiSendSpin antwortet nicht/, call);
    }
    assert.match(ui.t('relays.load_failed_because', { error: 'Failed to fetch' }), /MultiSendSpin antwortet nicht/);
});

test('the wizard exposes the current step and focuses its heading when moving forward and back', async t => {
    const ui = await loadUI(t);
    const { document } = ui;
    const dialog = document.getElementById('onboardingWizard');
    ui.bootstrap.Modal = class { show() { dialog.dispatchEvent(new ui.Event('shown.bs.modal')); } };
    ui.fetch = async () => ({ ok: true, json: async () => ({ cards: [], devices: [], sinks: [] }) });
    const check = (step, heading) => {
        const current = document.querySelectorAll('#wizardProgress [aria-current="step"]');
        assert.equal(current.length, 1);
        assert.equal(current[0].querySelector('.wizard-step-label').textContent, ui.t(step));
        assert.equal(document.activeElement.textContent.trim(), ui.t(heading));
        assert.equal(document.activeElement.tabIndex, -1, 'step headings are focusable without adding a tab stop');
    };

    await ui.eval('Wizard.init()');
    await ui.eval('Wizard.show()');
    check('wizard.step_welcome', 'wizard.welcome');
    await ui.eval('Wizard.nextStep()');
    check('wizard.step_identify', 'wizard.identify_title');
    await ui.eval('Wizard.prevStep()');
    check('wizard.step_welcome', 'wizard.welcome');
});

test('the assistant marks the relay step once it knows the boards', async t => {
    const ui = await loadUI(t);
    ui.fetch = async () => ({ ok: true, json: async () => ({ boards: [board] }) });
    await ui.eval('Wizard.currentStep = Wizard.STEPS.findIndex(step => step.id === "triggers"); Wizard.renderProgress(); Wizard.renderStep()');
    assert.match(ui.document.querySelector('.wizard-step[aria-current="step"]').textContent, /Relays/);
    assert.equal(ui.document.activeElement.textContent, ui.t('wizard.relays_title'));
});

// These never reach the web UI: logs, the report, Home Assistant, PulseAudio's own answers and names of things.
const notShown = new Set([
    'Password required', 'Open this page in Home Assistant, through the trusted proxy or on this computer.',
    'it needs WEB_PASSWORD, too', 'it is not one IPv4 address', '(no answer)', 'no-cache, must-revalidate',
    'Sendspin-only Multi-Room Audio Controller', 'Unknown API address', 'held on',
    ' on sink #', ' on card #', 'Default Sink: ', 'Monitor of Sink', 'Active Profile', 'Owner Module', 'Sample Specification', 'Channel Map',
    'FTDI relay board', 'USB HID relay board', '{kind:?} Relay Board ({channels}ch, {})', 'Mock 8-Channel FTDI Relay Board', 'USBRelay4 - 4 Channel USB HID Relay',
    'Generic 8-Channel USB HID Relay', 'Sainsmart 16-Channel Modbus Relay',
    'Multi-Room Audio', 'The sound card is missing.', 'Music Assistant was not found in the network.', 'Not connected to Music Assistant.',
    'Relay board', 'The relay board is not connected.', '{board} relay {}', '{name} always on',
    'Card will boot {state}.', 'Auto-resume {state}', 'Relay {id}/{channel} set to {state}', 'Override {state}.',
    'Authorization: Bearer {token}', 'the loop above never ends', 'Amp {}', 'The handshake is not JSON.', 'Only the JSON protocol is supported.', 'Turn off after',
    'Logs cleared', 'Onboarding completed', 'Onboarding skipped', 'Onboarding reset. Wizard will show on next page load.'
]);

function serverMessages() {
    const src = join(__dirname, '../../src');
    const messages = new Set();
    for (const file of readdirSync(src, { recursive: true }).filter(file => file.endsWith('.rs') && file !== 'update.rs')) {
        const [code] = readFileSync(join(src, file), 'utf8').split(/#\[cfg\(test\)\]\r?\nmod tests/);
        // Comments, characters and raw strings are only here so that their quotes do not count.
        for (const { 2: text, index } of code.matchAll(/\/\/[^\n]*|'(?:\\.|[^\\'])'|r(#*)"[^]*?"\1|"((?:\\[^]|[^"\\])*)"/g)) {
            if (text === undefined || text.startsWith('Version: {}') || /(?:info|debug|warn|error|expect)!?\(\s*$/.test(code.slice(Math.max(0, index - 40), index))) continue;
            const message = text.replace(/\\\r?\n\s*/g, '').replace(/\\(.)/g, '$1');
            if (/[a-z]{2,}[,:]? [{'a-zA-Z]/.test(message)) messages.add(message);
        }
    }
    return messages;
}

test('every message of the server that the web UI can show is translated', async t => {
    const messages = serverMessages();
    assert.ok(messages.size > 100, 'the messages are found');
    assert.deepEqual([...notShown].filter(message => !messages.has(message)), [], 'the list above is up to date');
    const ui = await loadUI(t);
    ui.eval(`texts = ${JSON.stringify(texts('de'))}`);
    const example = message => message.replace(/\{[^{}]*\}/g, '7');
    const left = [...messages].filter(message => !notShown.has(message) && ui.serverText(example(message)) === example(message));
    assert.deepEqual(left, []);
    assert.equal(ui.serverText("Zone 'Bad' already exists."), 'Die Zone „Bad“ gibt es schon.');
    assert.equal(ui.serverText('The relay board cannot be opened: The relay board is not plugged in.'), 'Das Relaisboard lässt sich nicht öffnen: Das Relaisboard ist nicht angesteckt.');
    assert.equal(ui.serverText('Turn off after must be between 0 and 3600 seconds.'), 'Ausschalten nach: Erlaubt sind 0 bis 3600 Sekunden.');
    assert.equal(ui.serverText('something new'), 'something new');
});
