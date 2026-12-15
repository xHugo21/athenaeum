(() => {
  const chat = document.getElementById('chat');
  const form = document.getElementById('chat-form');
  const log = document.getElementById('chat-log');
  if (!chat || !form || !log) return;

  const input = document.getElementById('chat-input');
  const send = document.getElementById('chat-send');
  const turns = [];
  let busy = false;

  const el = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };

  const bottom = () => {
    const latest = log.lastElementChild;
    if (latest) latest.scrollIntoView({ block: 'nearest', behavior: 'smooth' });
  };

  const INLINE = /`([^`]+)`|\*\*([^*]+)\*\*|__([^_]+)__|\*([^*\n]+)\*|_([^_\n]+)_|\[([^\]]+)\]\(([^)\s]+)\)/g;
  const BLOCK = /^\s*(#{1,6}\s|>|[-*+]\s|\d+[.)]\s|\||```|---|\*\*\*|___)/;

  const inline = text => {
    const frag = document.createDocumentFragment();
    let at = 0;
    for (const match of text.matchAll(INLINE)) {
      if (match.index > at) frag.append(text.slice(at, match.index));
      at = match.index + match[0].length;
      const [, code, strong, strongAlt, em, emAlt, label, href] = match;
      if (code !== undefined) frag.append(el('code', null, code));
      else if (strong ?? strongAlt) frag.append(nest('strong', inline(strong ?? strongAlt)));
      else if (em ?? emAlt) frag.append(nest('em', inline(em ?? emAlt)));
      else if (/^(https?:\/\/|\/)/.test(href)) {
        const anchor = el('a', null, label);
        anchor.href = href;
        if (href.startsWith('http')) {
          anchor.target = '_blank';
          anchor.rel = 'noopener noreferrer';
        }
        frag.append(anchor);
      } else frag.append(match[0]);
    }
    if (at < text.length) frag.append(text.slice(at));
    return frag;
  };

  const nest = (tag, content) => {
    const node = el(tag);
    node.append(content);
    return node;
  };

  const cells = line => line.trim().replace(/^\||\|$/g, '').split('|').map(cell => cell.trim());

  const piped = (head, rows) => {
    const wrap = el('div', 'msg-table');
    const table = el('table');
    const headRow = el('tr');
    head.forEach(cell => headRow.append(nest('th', inline(cell))));
    const body = el('tbody');
    rows.forEach(row => {
      const tr = el('tr');
      head.forEach((_, index) => tr.append(nest('td', inline(row[index] || ''))));
      body.append(tr);
    });
    const thead = el('thead');
    thead.append(headRow);
    table.append(thead, body);
    wrap.append(table);
    return wrap;
  };

  const blocks = lines => {
    const frag = document.createDocumentFragment();
    let index = 0;
    while (index < lines.length) {
      const line = lines[index];
      const heading = line.match(/^\s*(#{1,6})\s+(.*)$/);
      if (!line.trim()) {
        index += 1;
      } else if (line.trim().startsWith('```')) {
        const body = [];
        index += 1;
        while (index < lines.length && !lines[index].trim().startsWith('```')) body.push(lines[index++]);
        index += 1;
        frag.append(nest('pre', el('code', null, body.join('\n'))));
      } else if (/^\s*\|/.test(line) && /^\s*\|?[\s:|-]*-[\s:|-]*\|/.test(lines[index + 1] || '')) {
        const head = cells(line);
        index += 2;
        const rows = [];
        while (index < lines.length && /^\s*\|/.test(lines[index])) rows.push(cells(lines[index++]));
        frag.append(piped(head, rows));
      } else if (heading) {
        frag.append(nest(`h${Math.min(heading[1].length + 1, 6)}`, inline(heading[2])));
        index += 1;
      } else if (/^\s*(?:---|\*\*\*|___)\s*$/.test(line)) {
        frag.append(el('hr'));
        index += 1;
      } else if (/^\s*>/.test(line)) {
        const body = [];
        while (index < lines.length && /^\s*>/.test(lines[index])) body.push(lines[index++].replace(/^\s*>\s?/, ''));
        frag.append(nest('blockquote', blocks(body)));
      } else if (/^\s*(\d+[.)]|[-*+])\s+/.test(line)) {
        const ordered = /^\s*\d+[.)]\s+/.test(line);
        const pattern = ordered ? /^\s*\d+[.)]\s+(.*)$/ : /^\s*[-*+]\s+(.*)$/;
        const list = el(ordered ? 'ol' : 'ul');
        while (index < lines.length) {
          const item = lines[index].match(pattern);
          if (!item) break;
          const li = nest('li', inline(item[1]));
          index += 1;
          const rest = [];
          while (index < lines.length && /^\s{2,}\S/.test(lines[index])) rest.push(lines[index++].slice(2));
          if (rest.length) li.append(blocks(rest));
          list.append(li);
        }
        frag.append(list);
      } else {
        const paragraph = [];
        do paragraph.push(lines[index++].trim());
        while (index < lines.length && lines[index].trim() && !BLOCK.test(lines[index]));
        frag.append(nest('p', inline(paragraph.join(' '))));
      }
    }
    return frag;
  };

  const fill = (node, text) => {
    node.textContent = '';
    node.append(blocks(text.replace(/\r/g, '').split('\n')));
  };

  const table = (columns, rows, links) => {
    const wrap = el('div', 'msg-table');
    const grid = el('table');
    const head = el('thead');
    const headRow = el('tr');
    columns.forEach(column => headRow.append(el('th', null, column)));
    head.append(headRow);
    const body = el('tbody');
    const idAt = columns.findIndex(column => links.includes(column));
    const titleAt = columns.indexOf('title');
    rows.forEach(row => {
      const tr = el('tr');
      row.forEach((cell, index) => {
        const td = el('td');
        const linkAt = titleAt >= 0 ? titleAt : idAt;
        if (idAt >= 0 && index === linkAt && cell !== null) {
          const anchor = el('a', null, String(cell));
          anchor.href = `/books/${row[idAt]}`;
          td.append(anchor);
        } else {
          td.textContent = cell === null ? '—' : String(cell);
        }
        tr.append(td);
      });
      body.append(tr);
    });
    grid.append(head, body);
    wrap.append(grid);
    return wrap;
  };

  const user = text => {
    const wrap = el('div', 'msg user');
    wrap.append(el('p', 'msg-text', text));
    return wrap;
  };

  const spent = usage => {
    if (!usage || (!usage.input && !usage.output)) return null;
    return el('p', 'msg-cost', `${usage.input.toLocaleString()} in · ${usage.output.toLocaleString()} out`);
  };

  const bookRow = book => [
    book.title,
    book.author,
    book.rating ? book.rating.toFixed(2) : null,
    book.votes,
    book.year ? String(book.year).slice(0, 4).replace(/^0+/, '') || null : null,
    book.pages,
  ];

  const queryBlock = entry => {
    const block = el('details', 'msg-sql');
    block.append(el('summary', null, entry.error ? 'SQL · failed' : 'SQL'), el('pre', null, entry.sql));
    const rows = entry.rows || [];
    if (entry.error) block.append(el('p', 'msg-capped msg-fail', entry.error));
    else if (entry.columns?.length) {
      block.append(table(entry.columns, rows, entry.links || []));
      if (rows.length === 100) block.append(el('p', 'msg-capped', 'Showing the first 100 rows.'));
    }
    return block;
  };

  const catalogueBlock = entry => {
    const block = el('details', 'msg-sql');
    block.append(el('summary', null, `Hardcover: ${entry.action}`));
    if (entry.error) block.append(el('p', 'msg-capped msg-fail', entry.error));
    const books = entry.books || [];
    if (books.length) block.append(table(['title', 'author', 'rating', 'votes', 'year', 'pages'], books.map(bookRow), []));
    return block;
  };

  const follow = () => {
    const doc = document.documentElement;
    if (doc.scrollHeight - window.scrollY - window.innerHeight < 200) {
      log.lastElementChild?.scrollIntoView({ block: 'end' });
    }
  };

  const segments = reply => {
    let open = null;
    let frame = 0;
    const close = () => {
      if (!open) return;
      open.paint();
      open = null;
    };
    const append = (kind, text) => {
      if (!open || open.kind !== kind) {
        close();
        const segment = { kind, text: '', paint: null };
        if (kind === 'reasoning') {
          const node = el('details', 'msg-think');
          const body = el('div', 'msg-think-body');
          node.append(el('summary', null, 'Thinking'), body);
          segment.paint = () => { body.textContent = segment.text; };
          reply.append(node);
        } else {
          const node = el('div', 'msg-text msg-rich');
          segment.paint = () => fill(node, segment.text);
          reply.append(node);
        }
        open = segment;
      }
      open.text += text;
      if (!frame) {
        frame = requestAnimationFrame(() => {
          frame = 0;
          if (open) open.paint();
          follow();
        });
      }
    };
    return { append, close };
  };

  const failure = text => {
    const wrap = el('div', 'msg agent');
    wrap.append(el('p', 'msg-text msg-fail', text));
    return wrap;
  };

  const thinking = () => {
    const wrap = el('div', 'msg thinking');
    for (let i = 0; i < 3; i += 1) wrap.append(el('span', 'dot'));
    return wrap;
  };

  const settle = () => {
    busy = false;
    send.disabled = false;
    bottom();
  };

  const ask = async question => {
    busy = true;
    send.disabled = true;
    chat.removeAttribute('data-empty');
    log.append(user(question));
    const wait = thinking();
    log.append(wait);
    bottom();

    const reply = el('div', 'msg agent');
    const stream = segments(reply);
    let seen = false;
    let answer = '';
    const reveal = () => {
      if (seen) return;
      seen = true;
      wait.remove();
      log.append(reply);
      bottom();
    };
    const handle = event => {
      reveal();
      if (event.type === 'reasoning') stream.append('reasoning', event.text);
      else if (event.type === 'answer') {
        answer += event.text;
        stream.append('answer', event.text);
      } else if (event.type === 'query' || event.type === 'catalogue') {
        stream.close();
        reply.append(event.type === 'query' ? queryBlock(event) : catalogueBlock(event));
        follow();
      } else if (event.type === 'usage') {
        const cost = spent(event);
        if (cost) reply.append(cost);
      } else if (event.type === 'error') {
        stream.close();
        reply.append(el('p', 'msg-text msg-fail', event.message));
      }
    };

    try {
      const response = await fetch('/chat', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ q: question, turns }),
      });
      if (!response.ok || !response.body) throw new Error('no stream');
      const reader = response.body.getReader();
      const decoder = new TextDecoder();
      let buffer = '';
      for (;;) {
        const { value, done } = await reader.read();
        if (done) break;
        buffer += decoder.decode(value, { stream: true });
        let cut;
        while ((cut = buffer.indexOf('\n\n')) >= 0) {
          const line = buffer.slice(0, cut).split('\n').find(row => row.startsWith('data:'));
          buffer = buffer.slice(cut + 2);
          if (!line) continue;
          let event;
          try {
            event = JSON.parse(line.slice(5).trim());
          } catch {
            continue;
          }
          handle(event);
        }
      }
      stream.close();
      if (!seen) {
        wait.remove();
        log.append(failure('The answer never arrived. Try again.'));
      } else if (answer) {
        turns.push({ q: question, answer });
      }
    } catch {
      wait.remove();
      log.append(failure('Could not reach the server. Try again.'));
    }
    settle();
  };

  const submit = () => {
    const question = input.value.trim();
    if (!question || busy) return;
    input.value = '';
    input.style.height = 'auto';
    input.blur();
    ask(question);
  };

  form.addEventListener('submit', event => {
    event.preventDefault();
    submit();
  });

  input.addEventListener('keydown', event => {
    if (event.key === 'Enter' && !event.shiftKey) {
      event.preventDefault();
      submit();
    }
  });

  input.addEventListener('input', () => {
    input.style.height = 'auto';
    input.style.height = `${Math.min(input.scrollHeight, 160)}px`;
  });
})();
