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

  const agent = data => {
    const wrap = el('div', 'msg agent');
    if (data.catalogue) {
      const books = data.catalogue.books || [];
      const rows = books.map(book => [
        book.title,
        book.author,
        book.rating ? book.rating.toFixed(2) : null,
        book.votes,
        book.year ? String(book.year).slice(0, 4).replace(/^0+/, '') || null : null,
        book.pages,
      ]);
      const block = el('details', 'msg-sql');
      block.append(el('summary', null, `Hardcover: ${data.catalogue.action}`));
      block.append(table(['title', 'author', 'rating', 'votes', 'year', 'pages'], rows, []));
      wrap.append(block);
    }
    (data.queries || []).forEach(entry => {
      const rows = entry.rows || [];
      const query = el('details', 'msg-sql');
      query.append(el('summary', null, 'SQL'), el('pre', null, entry.sql));
      if (entry.columns?.length) {
        query.append(table(entry.columns, rows, entry.links || []));
        if (rows.length === 100) query.append(el('p', 'msg-capped', 'Showing the first 100 rows.'));
      }
      wrap.append(query);
    });
    if (data.answer) wrap.append(el('p', 'msg-text', data.answer));
    const tokens = spent(data.usage);
    if (tokens) wrap.append(tokens);
    return wrap;
  };

  const failure = text => {
    const wrap = el('div', 'msg agent error');
    wrap.append(el('p', 'msg-text', text));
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
    try {
      const response = await fetch('/chat', {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ q: question, turns }),
      });
      const data = await response.json();
      wait.remove();
      if (data.error) {
        log.append(failure(data.error));
      } else {
        log.append(agent(data));
        turns.push({ q: question, answer: data.answer || '' });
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
