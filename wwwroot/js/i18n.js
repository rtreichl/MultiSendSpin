// The texts of the web UI live in translations/<language>.json. English is the reference: a text that
// a language lacks appears in English. A new language is one file there and one line here.
const LANGUAGES = { en: 'English', de: 'Deutsch' };

// Behind Home Assistant the page shares its storage with it, hence the prefix.
function getSetting(name) {
    try { return localStorage.getItem('multisendspin.' + name); } catch { return null; }
}

function setSetting(name, value) {
    try {
        if (value) localStorage.setItem('multisendspin.' + name, value);
        else localStorage.removeItem('multisendspin.' + name);
    } catch { /* storage is blocked, the choice ends with the page */ }
}

const language = [getSetting('language'), ...navigator.languages]
    .flatMap(wanted => [wanted, wanted?.split('-')[0]])
    .find(wanted => Object.hasOwn(LANGUAGES, wanted)) ?? 'en';

let englishTexts = {};
let texts = {};
let serverPatterns = [];

/** The text for a key such as 'players.add', as plain text. Values fill its {placeholders}. */
function t(key, values = {}) {
    const find = all => key.split('.').reduce((part, name) => part?.[name], all);
    return String(find(texts) ?? find(englishTexts) ?? key)
        .replace(/\{(\w+)\}/g, (placeholder, name) => values[name] ?? placeholder);
}

/** Like t(), for use inside HTML, also in attributes. */
function th(key, values) {
    return t(key, values).replace(/[&<>"']/g, char => `&#${char.charCodeAt(0)};`);
}

/** Translates a message of the server, which always speaks English. Unknown ones stay as they are. */
function serverText(message) {
    for (const { key, pattern } of message ? serverPatterns : []) {
        const match = pattern.exec(message);
        if (!match) continue;
        const values = { ...match.groups };
        if (values.error) values.error = serverText(values.error);
        return t(key, values);
    }
    return message;
}

// The English texts under "server" double as patterns. The one with the most fixed text comes first.
function buildServerPatterns(server) {
    const fixed = text => text.replace(/\{\w+\}/g, '').length;
    return Object.entries(server ?? {})
        .sort(([, a], [, b]) => fixed(b) - fixed(a))
        .map(([name, text]) => ({
            key: 'server.' + name,
            pattern: new RegExp('^' + text.replace(/[.*+?^$()|[\]\\]/g, '\\$&').replace(/\{(\w+)\}/g, '(?<$1>.+?)') + '$', 's')
        }));
}

// index.html holds [[key]] in place of every text.
function translatePage() {
    const fill = text => text.replace(/\[\[([\w.]+)\]\]/g, (_, key) => t(key));
    const walker = document.createTreeWalker(document.documentElement, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT);
    for (let node = walker.currentNode; node; node = walker.nextNode()) {
        for (const part of node.attributes ?? [node]) {
            if (part.nodeValue.includes('[[')) part.nodeValue = fill(part.nodeValue);
        }
    }
}

async function loadTexts(name) {
    // Without no-cache the browser could keep the texts of the version before an update.
    const response = await fetch(`./translations/${name}.json`, { cache: 'no-cache' });
    if (!response.ok) throw new Error(`No texts for ${name}: ${response.status}`);
    return response.json();
}

/** Resolves once t() works and the page is translated. Everything that shows text waits for it. */
const textsReady = (async () => {
    const [english, chosen] = await Promise.allSettled([loadTexts('en'), loadTexts(language)]);
    for (const { reason } of [english, chosen]) if (reason) console.error(reason);
    englishTexts = english.value ?? {};
    texts = chosen.value ?? {};
    serverPatterns = buildServerPatterns(englishTexts.server);
    if (document.readyState === 'loading') {
        await new Promise(resolve => document.addEventListener('DOMContentLoaded', resolve));
    }
    translatePage();
    document.documentElement.lang = language;
    document.documentElement.classList.remove('without-texts');
})();
