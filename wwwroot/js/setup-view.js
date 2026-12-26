// The setup page: which sound card and relay board feeds which output and amp. It only shows; the dialogs change things.

const SETUP_COLUMNS = ['setup.container', 'setup.cards_and_boards', 'setup.outputs_and_relays', 'setup.amps'];
const SETUP_KINDS = {
    container: { icon: 'fa-server', open: () => openSystemSettingsModal() },
    card: { icon: 'fa-sd-card', open: () => openSoundCardsModal() },
    board: { icon: 'fa-bolt', open: () => openTriggersModal() },
    output: { icon: 'fa-layer-group', open: () => openCustomSinksModal() },
    device: { icon: 'fa-volume-up', open: () => openSoundCardsModal() },
    relay: { icon: 'fa-power-off', open: () => openTriggersModal() },
    amp: { icon: 'fa-volume-up', open: () => openTriggersModal() }
};

// What is connected to what, without any drawing. A link's label says through what: channels, relay number or GPIO pin.
function buildSetup({ version, cards, devices, sinks, players, boards }) {
    const nodes = [];
    const links = [];
    const add = (id, column, kind, title, details = [], more = {}) => {
        const node = { id, column, kind, title, details: details.filter(Boolean), players: [], state: '', ...more };
        nodes.push(node);
        return node;
    };
    const link = (from, to, label, active) => links.push({ from, to, label, active });
    const unique = list => [...new Set(list)];
    const sinkOf = name => sinks.find(sink => sink.name === name);

    const cardOf = device => {
        const card = device && cards.find(card => card.index === device.cardIndex);
        return card ? `card:${card.name}` : `card:${device?.id}`;
    };
    // The cards behind an output with the channels it uses there, also through remapped and combined outputs.
    const sourcesOf = (name, seen = new Set()) => {
        if (seen.has(name)) return [];
        seen.add(name);
        const sink = sinkOf(name);
        if (sink?.type === 'Combine') return sink.slaves.flatMap(slave => sourcesOf(slave, seen));
        if (sink && sinkOf(sink.masterSink)) return sourcesOf(sink.masterSink, seen);
        const id = sink ? sink.masterSink : name;
        const channels = sink ? sink.channelMappings.map(map => formatChannelName(map.masterChannel)) : [t('setup.all_channels')];
        return [{ card: cardOf(devices.find(device => device.id === id) ?? { id }), id, channels }];
    };

    const deviceOf = player => player.device || devices.find(device => device.isDefault)?.id || t('setup.default_output');
    const names = unique([...sinks.map(sink => sink.name), ...sinks.flatMap(sink => sink.slaves ?? []), ...players.map(deviceOf)]);
    // In the order of the cards and combined outputs last: that way few lines cross.
    const place = ({ name, sources }) => {
        const card = cards.findIndex(card => `card:${card.name}` === sources[0]?.card);
        return (card < 0 ? cards.length : card) + (sinkOf(name)?.slaves ? 1000 : 0);
    };
    const outputs = names.map(name => {
        const own = players.filter(player => deviceOf(player) === name);
        return { name, sources: sourcesOf(name), players: own, playing: own.some(player => player.state === 'Playing') };
    }).sort((a, b) => place(a) - place(b));
    const used = new Set(outputs.flatMap(output => output.sources.map(source => source.card)));
    const playing = new Set(outputs.filter(output => output.playing).flatMap(output => output.sources.map(source => source.card)));

    const servers = unique(players.map(player => player.serverName).filter(Boolean));
    add('container', 0, 'container', 'MultiSendSpin', [
        t('setup.version', { version }),
        servers.length ? t('setup.connected_to', { servers: servers.join(', ') }) : players.length && t('setup.no_server')
    ]);

    for (const card of cards) {
        const id = `card:${card.name}`;
        const own = devices.filter(device => device.cardIndex === card.index && !device.sinkType);
        if (!used.has(id) && own.length && own.every(device => device.hidden)) continue;
        const bus = [getDeviceBusType(own[0]), getCardBusType(card.name, card.activeProfile)].find(type => type !== 'unknown');
        const profile = card.profiles?.find(profile => profile.name === card.activeProfile)?.description ?? card.activeProfile;
        add(id, 1, 'card', card.description || card.name, [own[0]?.alias, profile]);
        link('container', id, getBusTypeLabel(bus), playing.has(id));
    }
    for (const output of outputs) {
        for (const source of output.sources.filter(source => !nodes.some(node => node.id === source.card))) {
            const device = devices.find(device => device.id === source.id);
            add(source.card, 1, 'card', device?.alias || device?.name || source.id, [!device && t('setup.not_connected')], { state: device ? '' : 'missing' });
            link('container', source.card, t('setup.audio'), playing.has(source.card));
        }
    }

    for (const { name, sources, players, playing } of outputs) {
        const sink = sinkOf(name);
        const device = devices.find(device => device.id === name);
        const broken = sink ? sink.state !== 'Loaded' : !device;
        add(`output:${name}`, 2, sink ? 'output' : 'device', sink?.description || device?.alias || device?.name || name, [
            sink?.type === 'Combine' && t('setup.combined'),
            broken && (serverText(sink?.errorMessage) || (sink ? t(`zones.state.${sink.state}`) : t('setup.not_connected'))),
            !players.length && t('setup.no_player')
        ], { state: broken ? 'missing' : '', players: players.map(player => ({ name: player.name, state: getStateDisplayName(player) })) });
        for (const card of unique(sources.map(source => source.card))) {
            const channels = unique(sources.filter(source => source.card === card).flatMap(source => source.channels));
            link(card, `output:${name}`, channels.join(', '), playing);
        }
    }

    const titleOf = name => nodes.find(node => node.id === `output:${name}`)?.title ?? name;
    for (const board of boards) {
        const id = `board:${board.boardId}`;
        const gpio = board.boardType === 'Gpio';
        const unused = board.triggers.filter(trigger => !trigger.customSinkNames.length);
        const missing = board.isConnected ? '' : 'missing';
        add(id, 1, 'board', board.displayName || board.boardId, [
            missing && (serverText(board.errorMessage) || t('setup.not_connected')),
            unused.length && t('setup.unused_relays', { count: unused.length, total: board.channelCount })
        ], { state: missing });
        const on = board.triggers.some(trigger => trigger.relayState === 'On');
        link('container', id, gpio ? 'GPIO' : ['USB', board.usbPath].filter(Boolean).join(' '), on);
        for (const trigger of board.triggers) {
            const on = trigger.relayState === 'On';
            // A relay that is on belongs to something, even if nobody said to what.
            if (unused.includes(trigger) && !on && !trigger.isOverridden) continue;
            const relay = `relay:${board.boardId}:${trigger.channel}`;
            const amp = `amp:${board.boardId}:${trigger.channel}`;
            add(relay, 2, 'relay', t('setup.relay', { number: trigger.channel }), [t(`relays.state.${trigger.relayState}`), trigger.isOverridden && t('setup.override')], { state: missing });
            link(id, relay, gpio ? `GPIO ${board.gpio?.lines?.[trigger.channel - 1] ?? '?'}` : t('setup.channel', { number: trigger.channel }), on);
            if (!trigger.customSinkNames.length) continue;
            add(amp, 3, 'amp', t('setup.amp', { rooms: trigger.customSinkNames.map(titleOf).join(', ') }), [on ? t('setup.power_on') : trigger.relayState === 'Off' ? t('setup.power_off') : t('setup.power_unknown')]);
            for (const output of outputs.filter(output => trigger.customSinkNames.includes(output.name))) {
                link(`output:${output.name}`, amp, t('setup.audio'), output.playing);
            }
            link(relay, amp, t('setup.power'), on);
        }
    }

    const ampsOf = (name, seen = new Set()) => {
        if (seen.has(name)) return [];
        seen.add(name);
        const own = links.filter(link => link.from === `output:${name}`).map(link => link.to);
        return own.length ? own : (sinkOf(name)?.slaves ?? []).flatMap(slave => ampsOf(slave, seen));
    };
    // The combined outputs are last, so they find the amps of the others.
    for (const output of outputs) {
        const from = `output:${output.name}`;
        const amps = unique(ampsOf(output.name));
        if (amps.some(amp => links.some(link => link.from === from && link.to === amp))) continue;
        if (!amps.length) amps.push(add(`speakers:${output.name}`, 3, 'amp', t('setup.speakers'), [t('setup.no_relay')]).id);
        amps.forEach(amp => link(from, amp, t('setup.audio'), output.playing));
    }

    const missing = new Set(nodes.filter(node => node.state === 'missing').map(node => node.id));
    for (const node of nodes) {
        if (!node.state && links.some(link => link.active && (link.to === node.id || link.from === node.id))) node.state = 'on';
    }
    const outputOf = amp => outputs.findIndex(output => links.some(link => link.to === amp.id && link.from === `output:${output.name}`));
    nodes.sort((a, b) => a.column - b.column || (a.column === 3 ? outputOf(a) - outputOf(b) : 0));
    return {
        nodes,
        links: links.map(({ from, to, label, active }) => ({
            from, to, label, state: missing.has(from) || missing.has(to) ? 'missing' : active ? 'on' : ''
        }))
    };
}

function renderSetup({ nodes, links }) {
    const graph = document.getElementById('setup-graph');
    const focused = document.activeElement?.dataset.key;
    const titleOf = id => nodes.find(node => node.id === id).title;
    const box = node => `
        <div class="setup-node setup-${node.kind} ${node.state && `is-${node.state}`}" data-node="${escapeAttr(node.id)}">
            <button type="button" class="setup-title" data-key="${escapeAttr(node.id)}" data-kind="${node.kind}">
                <i class="fas ${SETUP_KINDS[node.kind].icon}" aria-hidden="true"></i><span>${escapeHtml(node.title)}</span>
            </button>
            ${node.details.map(detail => `<div class="setup-detail">${escapeHtml(detail)}</div>`).join('')}
            ${node.players.map(player => `
                <button type="button" class="setup-player" data-key="${escapeAttr(`${node.id} ${player.name}`)}" data-player="${escapeAttr(player.name)}">
                    ${escapeHtml(player.name)}: ${escapeHtml(player.state)}
                </button>`).join('')}
            <ul class="setup-text">
                ${links.filter(link => link.to === node.id).map(link => `<li>${th('setup.link', { what: link.label, from: titleOf(link.from) })}</li>`).join('')}
            </ul>
        </div>`;
    graph.innerHTML = `
        <svg class="setup-lines" aria-hidden="true"></svg>
        ${SETUP_COLUMNS.map((title, column) => `
            <section class="setup-column">
                <h3>${th(title)}</h3>
                <div class="setup-boxes">${nodes.filter(node => node.column === column).map(box).join('')
                    || '<p class="text-muted small">' + th('setup.none') + '</p>'}</div>
            </section>`).join('')}`;
    graph.querySelectorAll('[data-kind]').forEach(button => button.addEventListener('click', SETUP_KINDS[button.dataset.kind].open));
    graph.querySelectorAll('[data-player]').forEach(button => button.addEventListener('click', () => openEditPlayerModal(button.dataset.player)));
    if (focused) [...graph.querySelectorAll('[data-key]')].find(button => button.dataset.key === focused)?.focus();
    drawSetupLines(links);
}

// Narrow screens hide the lines with CSS and show the connections as text instead.
function drawSetupLines(links) {
    const graph = document.getElementById('setup-graph');
    const origin = graph.getBoundingClientRect();
    const boxes = new Map([...graph.querySelectorAll('[data-node]')].map(box => [box.dataset.node, box.getBoundingClientRect()]));
    graph.querySelector('.setup-lines').innerHTML = links.map((link, index) => {
        const from = boxes.get(link.from);
        const to = boxes.get(link.to);
        // Every line ends at its own height, so that two labels never cover each other.
        const incoming = links.filter(other => other.to === link.to);
        const x1 = from.right - origin.left;
        const y1 = from.top - origin.top + from.height / 2;
        const x2 = to.left - origin.left;
        const y2 = to.top - origin.top + to.height * (incoming.indexOf(link) + 1) / (incoming.length + 1);
        const middle = (x1 + x2) / 2;
        const parts = link.label.split(', ');
        const label = parts.length > 2 ? t('setup.channel_count', { count: parts.length }) : link.label;
        return `
            <path class="${link.state && `is-${link.state}`}" d="M${x1} ${y1}C${middle} ${y1} ${middle} ${y2} ${x2} ${y2}"/>
            <text class="${link.state && `is-${link.state}`}" x="${x2 - 8}" y="${y2 - 6}">${escapeHtml(label)}</text>`;
    }).join('');
}

let setupShown = '';
let setupTimer = null;

async function loadSetup() {
    const error = document.getElementById('setup-error');
    try {
        const [about, cards, devices, sinks, players, triggers] = await Promise.all(
            ['', '/cards', '/devices', '/sinks', '/players', '/triggers'].map(async path => {
                const response = await fetch(`./api${path}`);
                if (!response.ok) throw new Error(`HTTP ${response.status}`);
                return response.json();
            }));
        const setup = buildSetup({
            version: about.version, cards: cards.cards, devices: devices.devices, sinks: sinks.sinks,
            players: players.players, boards: triggers.enabled ? triggers.boards : []
        });
        error.classList.add('d-none');
        if (JSON.stringify(setup) !== setupShown) {
            renderSetup(setup);
            setupShown = JSON.stringify(setup);
        }
    } catch (e) {
        error.textContent = t('setup.failed', { error: e.message });
        error.classList.remove('d-none');
    }
}

const setupVisible = () => !document.getElementById('setupView').classList.contains('d-none');

async function showSetupView() {
    showPlayersView();
    showView('setupView');
    location.hash = 'setup';
    setupShown = '';
    clearInterval(setupTimer);
    setupTimer = setInterval(() => {
        if (!setupVisible()) clearInterval(setupTimer);
        else if (!document.hidden) loadSetup();
    }, 5000);
    await loadSetup();
}

// #setup can be bookmarked, and the browser's back button leaves the page.
window.addEventListener('hashchange', () => {
    if ((location.hash === '#setup') === setupVisible()) return;
    if (setupVisible()) showPlayersView();
    else showSetupView();
});
// The boxes move with the window, and once more when the font arrives.
for (const [target, event] of [[window, 'resize'], [document.fonts, 'loadingdone']]) {
    target.addEventListener(event, () => {
        if (setupVisible() && setupShown) drawSetupLines(JSON.parse(setupShown).links);
    });
}
document.addEventListener('DOMContentLoaded', async () => {
    await textsReady;
    if (location.hash === '#setup') showSetupView();
});
