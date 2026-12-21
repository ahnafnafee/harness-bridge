// Keep paths, excerpts, warnings and other session content as text nodes.
function append(node, ...children) {
    node.append(...children.filter(child => child != null));
}

function el(tag, cls, ...children) {
    const node = document.createElement(tag);
    node.className = cls;
    append(node, ...children);
    return node;
}

const glyphs = {
    close: 'M6 6l12 12M6 18L18 6',
    back: 'M20 12H4m7-7-7 7 7 7',
    next: 'M4 12h16m-7-7 7 7-7 7',
    down: 'M6 9l6 6 6-6',
    check: 'M4 12l5 5L20 6',
    copy: 'M9 9h11v12H9zM5 16H3V3h11v3',
    file: 'M6 2h8l5 5v15H6zM14 2v6h5M10 12h5m-5 4h5',
    export: 'M12 4v11M7 9l5-5 5 5M4 14v6h16v-6',
    chat: 'M4 4h16v13H9l-5 4zM8 9h8m-8 4h5',
};
function icon(name) {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.setAttribute('viewBox', '0 0 24 24');
    svg.setAttribute('aria-hidden', 'true');
    const line = document.createElementNS(svg.namespaceURI, 'path');
    line.setAttribute('d', glyphs[name]);
    svg.append(line);
    return svg;
}

function button(text, action, cls = 'quiet', symbol) {
    const b = el('button', cls, symbol ? icon(symbol) : null, text);
    b.type = 'button';
    b.onclick = action;
    return b;
}
function iconButton(title, action, symbol) {
    const b = button('', action, 'round', symbol);
    b.setAttribute('aria-label', title);
    b.title = title;
    return b;
}

const note = text => el('p', 'note', text);
const detail = (label, value) => el('div', 'fact', el('span', '', label), value);
const fold = (title, ...items) => el('details', 'fold', el('summary', '', title, icon('down')),
    el('div', 'fields', ...items));
function copyable(label, text) {
    const copy = button('Copy', async () => {
        try {
            await navigator.clipboard.writeText(text);
            copy.textContent = 'Copied';
        } catch {
            const range = document.createRange();
            range.selectNodeContents(value);
            window.getSelection().removeAllRanges();
            window.getSelection().addRange(range);
            copy.textContent = 'Selected';
        }
    }, 'quiet', 'copy');
    const value = el('span', 'value', text);
    copy.setAttribute('aria-label', 'Copy ' + label);
    return detail(label, el('div', 'copy-row', value, copy));
}

function field(label, key, draft, placeholder = '', type = 'text') {
    const input = el('input', '');
    input.name = key;
    input.type = type;
    input.placeholder = placeholder;
    input.autocomplete = 'off';
    input.spellcheck = false;
    if (type === 'checkbox') {
        input.checked = !!draft[key];
        input.onchange = () => { draft[key] = input.checked; };
        return el('label', 'toggle', el('span', '', label), input);
    }
    input.value = draft[key] ?? '';
    input.oninput = () => { draft[key] = input.value; };
    if (type === 'number') {
        input.min = 1;
        input.required = true;
    }
    return el('label', 'field', label, input);
}

const locations = [
    ['codex', 'Codex'], ['claude', 'Claude Code'], ['pi', 'Pi agent directory'],
    ['omp', 'Oh My Pi agent directory'], ['opencode', 'OpenCode data directory'],
    ['qwen', 'Qwen Code'], ['agy', 'Antigravity CLI'], ['agy_ide', 'Antigravity IDE'],
    ['dsh', 'DeepSeek Harness'], ['qoder', 'Qoder CLI'], ['qoder_ide_db', 'Qoder IDE database'],
    ['zcode_db', 'ZCode database'], ['export', 'Web chat export'],
];
const children = draft => field('Include saved child sessions', 'include_subagents', draft, '', 'checkbox');
const pathValue = value => value?.trim() || null;

function changes(outcome) {
    const counts = new Map();
    for (const item of [outcome, ...(outcome.extra.child_sessions || [])]) {
        const extra = item.extra;
        for (const [key, events] of Object.entries(extra.fidelity?.known_changes || {})) {
            counts.set(key, (counts.get(key) || 0) + events.length);
        }
        for (const event of extra.resume_context_policy?.pruned_events || []) {
            counts.set(event.change, (counts.get(event.change) || 0) + 1);
        }
    }
    return counts.size ? fold('What changes in the conversation',
        ...Array.from(counts, ([key, count]) => el('div', 'change',
            key.replaceAll('_', ' '), el('strong', '', String(count))))) : null;
}

export function createFlows({root, api, catalog, close, refresh, record, choose}) {
    let current;
    const provider = id => catalog().providers.find(item => item.name === id);
    const label = id => provider(id)?.label || 'Portable file';

    function brand(id) {
        if (!provider(id)) return icon('file');
        const img = el('img', 'brand');
        img.alt = '';
        img.src = '/providers/' + encodeURIComponent(id) + '.png';
        return img;
    }
    function badge(id) {
        return el('span', 'provider', brand(id), label(id));
    }

    function reset() {
        current = null;
        root.removeAttribute('aria-busy');
        root.replaceChildren();
    }

    // Each screen owns its async response. Navigating away invalidates late results.
    function screen(title, subtitle, back) {
        reset();
        const heading = el('h2', '', title);
        heading.id = 'flow-title';
        heading.tabIndex = -1;
        const header = el('header', 'heading',
            back ? iconButton('Back', back, 'back') : null,
            el('div', '', subtitle && el('div', 'eyebrow', subtitle), heading),
            iconButton('Close', close, 'close'));
        const content = el('div', 'content');
        const alert = el('div', 'issue');
        alert.setAttribute('role', 'alert');
        const footer = el('footer', '', alert);
        const form = el('form', 'flow', header, content, footer);
        form.onsubmit = event => event.preventDefault();
        current = form;
        root.append(form);
        heading.focus({preventScroll:true});

        function submit(text, pending, task, secondary) {
            const go = el('button', 'primary', text, icon('next'));
            go.type = 'submit';
            footer.append(go);
            if (secondary) footer.append(secondary);
            form.onsubmit = async event => {
                event.preventDefault();
                if (form !== current || form.inert) return;
                form.inert = true;
                root.setAttribute('aria-busy', 'true');
                go.textContent = pending;
                alert.replaceChildren();
                try {
                    await task();
                } catch (error) {
                    if (form === current) alert.textContent = error.message;
                } finally {
                    if (form === current) {
                        form.inert = false;
                        root.removeAttribute('aria-busy');
                        go.replaceChildren(text, icon('next'));
                        footer.querySelector('button')?.focus();
                    }
                }
            };
        }
        return {content, footer, submit, active: () => current === form};
    }

    function settings(web = false) {
        const draft = {...catalog().settings};
        const view = screen(web ? 'Open web chats' : 'Source locations', 'Library');
        if (web) {
            append(view.content, el('div', 'brands', ...['chatgpt','claude-web','gemini-web'].map(brand)),
                note('Paste the path to your ChatGPT, Claude or Gemini export. Use a ZIP, folder or JSON file on this computer.'),
                field('Export path', 'export', draft, 'Path to your export'));
        } else {
            append(view.content, note('Leave a field blank to use its default location. Changes apply until you stop the local server.'),
                ...locations.map(([key, title]) => field(title, key, draft,
                    key === 'export' ? 'ZIP, folder or JSON file' : 'Use default')));
        }
        view.submit(web ? 'Find chats' : 'Save locations', 'Refreshing library…', async () => {
            if (web && !pathValue(draft.export)) throw Error('Enter the path to your web export.');
            await api('/api/settings', Object.fromEntries(Object.entries(draft)
                .map(([key, value]) => [key, pathValue(value)])));
            await refresh(web);
            if (!view.active()) return;
            if (!web) return close();
            const source = catalog().catalog.providers.find(p => p.info.export_required);
            if (source?.problem) throw Error(source.problem);
            if (!source) throw Error('No web chats found. Check the export path and try again.');
            close();
            choose?.(source.info.name);
        });
    }

    function start(session) {
        configure(session, {
            to: session?.provider === 'codex' ? 'claude' : 'codex',
            cwd: session?.cwd || '', name: session?.title || '',
            resume_max_chars: 750000,
        });
    }

    function destination(session, draft) {
        const options = catalog().providers.filter(p => p.writable && p.name !== session?.provider);
        const choice = el('select', '');
        choice.name = 'to';
        choice.setAttribute('aria-label', 'Destination tool');
        for (const item of options) choice.add(new Option(item.label, item.name));
        choice.value = draft.to;
        const selected = el('div', 'chosen');
        function update() {
            draft.to = choice.value;
            selected.replaceChildren(brand(draft.to), label(draft.to), icon('down'));
        }
        update();
        choice.onchange = update;
        return el('label', 'destination', 'Where should it go?', el('div', 'picker', selected, choice));
    }

    function configure(session, draft) {
        const web = provider(session?.provider)?.export_required;
        const reopen = () => configure(session, draft);
        const view = screen(session ? 'Transfer session' : 'Import a file', 'Step 1 of 2');
        if (session) {
            const excerpt = button('View conversation', () => conversation(session, reopen), 'quiet', 'chat');
            append(view.content, el('section', 'origin', badge(session.provider),
                el('h3', '', session.title || 'Untitled session'), excerpt));
        } else {
            append(view.content, field('Portable session file', 'file', draft, 'Path to a .hbridge.json file'),
                note('Paste the path to a file saved with harness-bridge. Saved child sessions import automatically.'),
                button('Open a web chat export instead', () => settings(true)));
        }
        const advanced = fold('Advanced options',
            session ? children(draft) : null,
            field('Shorten long reasoning and tool outputs if needed', 'prune_resume_context', draft, '', 'checkbox'),
            field('Rebuild unavailable context from readable history', 'rebuild_resume_context', draft, '', 'checkbox'),
            note('Rebuilding can bring back older messages. Hidden information cannot be restored.'),
            field('Resume limit in characters', 'resume_max_chars', draft, '', 'number'));
        const budget = advanced.querySelector('input[type=number]');
        budget.oninvalid = () => { advanced.open = true; };
        append(view.content, destination(session, draft),
            field('Project folder', 'cwd', draft, web ? 'Choose a folder for attachments' : 'Keep original folder'),
            web ? note('Required for web chats. Attachments will be copied here.') : null,
            field('Session title', 'name', draft, 'Keep original title'), advanced);
        view.submit('Preview transfer', 'Preparing preview…', async () => {
            if (!session && !pathValue(draft.file)) throw Error('Enter the path to your portable file.');
            if (web && !pathValue(draft.cwd)) throw Error('Enter a project folder for this chat.');
            const request = {
                ...draft, cwd: pathValue(draft.cwd), name: pathValue(draft.name),
                resume_max_chars: Number(draft.resume_max_chars),
                ...(session ? {from:session.provider, id:session.id} : {file:pathValue(draft.file)}),
            };
            const plan = await api('/api/preview', request);
            if (view.active()) review(session, request, plan, reopen);
        }, session ? button('Export portable file', () => saveFile(session, reopen), 'quiet', 'export') : null);
    }

    async function conversation(session, back) {
        const view = screen('Conversation', badge(session.provider), back);
        append(view.content, note('Reading the session…'));
        view.footer.append(button('Back to transfer', back, 'primary'));
        try {
            const data = await api('/api/inspect', {provider: session.provider, id: session.id});
            if (!view.active()) return;
            view.content.replaceChildren(el('h3', '', session.title || 'Untitled session'),
                note(data.messages.toLocaleString() + ' messages · ' + data.tool_calls.toLocaleString() + ' tool calls'),
                copyable('Session ID', session.id),
                detail('Resume size', data.resume_chars.toLocaleString() + ' characters'),
                data.unavailable_context ? el('p', 'warning', data.unavailable_context) : '',
                el('h3', '', 'Opening messages'),
                note(data.excerpt_messages.length ? 'Up to six messages, limited to 1,200 characters each.' : 'No messages to display.'),
                ...data.excerpt_messages.map(m => el('div', 'message', el('strong', '',
                    m.role === 'user' ? 'You' : 'Assistant'), el('p', '', m.text))));
        } catch (error) {
            if (view.active()) view.content.replaceChildren(el('p', 'warning', error.message));
        }
    }

    function saveFile(session, back) {
        const view = screen('Export portable file', badge(session.provider), back);
        const draft = {path: session.id.replace(/[^a-zA-Z0-9_-]/g, '_').slice(0, 80) + '.hbridge.json'};
        append(view.content, el('h3', '', session.title || 'Untitled session'),
            note('Save the conversation archive and resume context for import on another computer. Transfer project files and attachments separately.'),
            field('New file path', 'path', draft),
            note('Enter a full path or save in the folder where you started harness-bridge. Existing files stay untouched.'),
            children(draft));
        view.submit('Save file', 'Saving file…', async () => {
            const path = pathValue(draft.path);
            if (!path) throw Error('Enter a new file path.');
            const result = await api('/api/export', {provider:session.provider, id:session.id, path,
                include_subagents:!!draft.include_subagents});
            complete(session.title || 'Untitled session', session.provider, 'file', result);
        });
    }

    function review(session, request, plan, back) {
        const {outcome, warnings} = plan.preview;
        const view = screen('Review transfer', 'Step 2 of 2', back);
        const from = session?.provider || 'file';
        const title = request.name || session?.title || request.file || 'Untitled session';
        const {child_sessions, attachments} = outcome.extra;
        append(view.content,
            el('div', 'route', badge(from), icon('next'), badge(request.to)),
            detail('Session', title),
            request.cwd ? detail('Project folder', request.cwd) : null,
            child_sessions?.length ? detail('Child sessions', String(child_sessions.length)) : null,
            attachments ? detail('Attachments', attachments.files + ' files · ' + attachments.folder) : null,
            changes(outcome),
            fold('Destination details', detail('Saved location', outcome.location),
                detail('Session ID', outcome.native_id)),
            el('div', 'warnings', ...warnings.map(text => el('p', '', text))));
        // A failed request can consume a single-use plan. Never send it twice.
        view.submit('Transfer session', 'Transferring…', async () => {
            let result;
            try {
                result = await api('/api/write', {plan_id:plan.plan_id});
            } catch (error) {
                if (!view.active()) return;
                view.footer.replaceChildren(el('p', 'issue', error.message),
                    button('Return to setup', back, 'primary'));
                return;
            }
            complete(title, from, request.to, result);
        }, button('Edit transfer', back));
    }

    function complete(title, from, to, result) {
        const exported = to === 'file';
        const view = screen(exported ? 'File saved' : 'Session transferred', 'Complete');
        const attachments = result.extra?.attachments;
        append(view.content, el('div', 'success', icon('check')), el('h3', '', title),
            note(exported ? 'Choose Import on the other computer to continue.' :
                'Open ' + label(to) + ' to continue. Your original session is unchanged.'),
            !exported ? note(provider(to).note) : null,
            result.resume_context_unavailable?.length ? el('p', 'warning',
                'Some saved context is unavailable. Turn on context rebuilding when importing this file.') : null,
            result.native_id ? copyable('Session ID', result.native_id) : null,
            copyable('Saved location', result.location),
            attachments ? detail('Attachments', attachments.copied + ' copied · ' +
                attachments.already_present + ' already saved') : null);
        view.footer.append(button('Done', close, 'primary'));
        record({title, from, to, location:result.location, date:Date.now()});
        if (!exported) refresh().catch(() => {
            if (view.active()) append(view.content, note('Refresh the library to see your new session.'));
        });
    }

    return {
        session: start,
        settings: () => settings(),
        importFile: () => start(null),
        webExport: () => settings(true),
        reset,
    };
}
