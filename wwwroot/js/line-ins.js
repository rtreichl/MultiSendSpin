(() => {
    const section = document.getElementById('line-ins');
    const form = document.getElementById('line-in-form');
    const list = document.getElementById('line-in-list');
    const device = document.getElementById('line-in-device');
    const error = document.getElementById('line-in-error');
    let timer;
    let previous;
    let devices = [];

    async function request(path = '', method = 'GET', body) {
        const response = await fetch(`./api/line-ins${path}`, {
            method,
            headers: body ? { 'Content-Type': 'application/json' } : {},
            body: JSON.stringify(body)
        });
        if (!response.ok) {
            const data = await response.json().catch(() => ({}));
            throw new Error(serverText(data.message) || t('line_in.update_failed'));
        }
        return response.status === 204 ? null : response.json();
    }

    async function inputs() {
        try {
            error.textContent = '';
            devices = await request('/devices');
            previous = undefined;
            device.replaceChildren(new Option(devices.length ? t('line_in.choose') : t('line_in.none'), ''));
            for (const d of devices) device.add(new Option(d.description, d.id));
        } catch (e) {
            error.textContent = serverText(e.message);
        }
    }

    function button(label, style, action) {
        const el = document.createElement('button');
        el.className = `btn btn-sm btn-${style}`;
        el.textContent = label;
        el.onclick = async () => {
            try {
                error.textContent = '';
                await action();
                await refresh();
            } catch (e) {
                error.textContent = serverText(e.message);
            }
        };
        return el;
    }

    // The input of a source. One that is unplugged stays selected.
    function chooser(source) {
        const el = document.createElement('select');
        el.className = 'form-select form-select-sm w-auto mw-100';
        el.setAttribute('aria-label', t('line_in.input_of', { name: source.name }));
        if (!devices.some(d => d.id === source.device)) el.add(new Option(t('line_in.missing', { device: source.device }), source.device));
        for (const d of devices) el.add(new Option(d.description, d.id));
        el.value = source.device;
        el.onchange = () => change(source, { device: el.value });
        return el;
    }

    function autoStart(source) {
        const label = document.createElement('label');
        label.className = 'form-check-label small';
        const box = document.createElement('input');
        box.type = 'checkbox';
        box.className = 'form-check-input me-1';
        box.checked = source.autoStart;
        box.onchange = () => change(source, { autoStart: box.checked });
        label.append(box, t('line_in.auto_start'));
        return label;
    }

    async function change(source, body) {
        try {
            error.textContent = '';
            await request(`/${source.id}`, 'PUT', body);
        } catch (e) {
            error.textContent = serverText(e.message);
        }
        // Shows the saved values again if that failed.
        previous = undefined;
        await refresh();
    }

    async function refresh() {
        try {
            const sources = await request();
            if (!section.open || JSON.stringify(sources) === previous) return;
            previous = JSON.stringify(sources);
            list.replaceChildren();
            for (const source of sources) {
                const row = document.createElement('div');
                row.className = 'd-flex flex-wrap align-items-center gap-2 border-top py-2';
                const text = document.createElement('span');
                text.className = 'me-auto text-break';
                text.textContent = `${source.name}: ${serverText(source.status)}`;
                row.append(text, chooser(source), autoStart(source));
                row.append(button(t('line_in.trust'), source.unknownServer ? 'warning' : 'outline-secondary', () => {
                    const serverId = prompt(t('line_in.trust_confirm', { name: source.name }))?.trim();
                    if (serverId) return request(`/${source.id}`, 'PUT', { serverId });
                }));
                row.append(button(t('common.delete'), 'outline-danger', () => {
                    if (confirm(t('line_in.delete_confirm', { name: source.name }))) return request(`/${source.id}`, 'DELETE');
                }));
                list.append(row);
            }
        } catch (e) {
            previous = undefined;
            list.textContent = t('line_in.unavailable');
        }
    }

    form.onsubmit = async event => {
        event.preventDefault();
        try {
            error.textContent = '';
            await request('', 'POST', {
                name: document.getElementById('line-in-name').value.trim(),
                device: device.value,
                server: document.getElementById('line-in-server').value.trim() || null,
                serverId: document.getElementById('line-in-server-id').value.trim(),
                autoStart: document.getElementById('line-in-auto').checked
            });
            form.reset();
            await refresh();
        } catch (e) {
            error.textContent = serverText(e.message);
        }
    };
    document.getElementById('line-in-refresh').onclick = inputs;
    section.ontoggle = () => {
        clearInterval(timer);
        previous = undefined;
        list.replaceChildren();
        if (section.open) {
            inputs().then(refresh);
            timer = setInterval(refresh, 2000);
        }
    };
})();
