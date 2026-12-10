(() => {
  const form = document.getElementById('chat-form');
  const log = document.getElementById('chat-log');
  if (!form || !log) return;

  const input = document.getElementById('chat-input');
  const send = document.getElementById('chat-send');
  const hello = document.getElementById('chat-hello');
  const reset = document.getElementById('chat-new');
  const turns = [];
  let busy = false;

  const el = (tag, className, text) => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined) node.textContent = text;
    return node;
  };

  const bottom = () => log.lastElementChild?.scrollIntoView({ block: 'end', behavior: 'smooth' });

  const table = (columns, rows) => {
    const wrap = el('div', 'msg-table');
    const grid = el('table');
    const head = el('thead');
    const headRow = el('tr');
    columns.forEach(column => headRow.append(el('th', null, column)));
    head.append(headRow);
    const body = el('tbody');
    rows.forEach(row => {
      const tr = el('tr');
      row.forEach(cell => tr.append(el('td', null, cell === null ? '—' : String(cell))));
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

  const agent = data => {
    const wrap = el('div', 'msg agent');
    if (data.answer) wrap.append(el('p', 'msg-text', data.answer));
    const rows = data.rows || [];
    if (data.columns?.length) {
      const results = el('details', 'msg-results');
      results.append(el('summary', null, rows.length === 1 ? 'Show 1 row' : `Show ${rows.length} rows`));
      results.append(table(data.columns, rows));
      if (rows.length === 100) results.append(el('p', 'msg-capped', 'Showing the first 100 rows.'));
      wrap.append(results);
      if (data.sql) {
        const sql = el('details', 'msg-sql');
        sql.append(el('summary', null, 'SQL'), el('pre', null, data.sql));
        wrap.append(sql);
      }
    }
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
    input.focus();
    bottom();
  };

  const ask = async question => {
    busy = true;
    send.disabled = true;
    hello.hidden = true;
    reset.hidden = false;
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
        turns.push({ q: question, sql: data.sql || '', answer: data.answer || '' });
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

  document.querySelectorAll('.chip').forEach(chip => {
    chip.addEventListener('click', () => {
      input.value = chip.textContent;
      submit();
    });
  });

  reset.addEventListener('click', () => {
    turns.length = 0;
    log.replaceChildren(hello);
    hello.hidden = false;
    reset.hidden = true;
    input.value = '';
    input.style.height = 'auto';
    input.focus();
  });
})();
