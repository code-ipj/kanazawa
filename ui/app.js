const { invoke } = window.__TAURI__.core;
const { listen } = window.__TAURI__.event;
const $ = (s) => document.querySelector(s);
const fmt = (n, d = 2) => (n >= 0 ? '+' : '') + n.toFixed(d);
const esc = (s) => String(s).replace(/[&<>"]/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c]));
const short = (k) => `${k.slice(0, 4)}…${k.slice(-4)}`;
const solscan = (k) => `https://solscan.io/account/${k}`;
const addr = (k) => `<span class="mono" title="${k}">${short(k)}</span>`;

function settings() {
  const s = JSON.parse(localStorage.getItem('kz') || '{}');
  return {
    rpc: s.rpc || '', ws: s.ws || '',
    ignore: (s.ignore || '').split(',').map((x) => x.trim()).filter(Boolean),
    baseline: +s.baseline || 0.01, dev_buy_sol: +s.devbuy || 20, fast_secs: +s.fast || 180,
    spray_wallets: +s.spray || 5, balances: !!s.bal,
  };
}
function loadForm() {
  const s = JSON.parse(localStorage.getItem('kz') || '{}');
  for (const [k, id] of [['rpc','s-rpc'],['ws','s-ws'],['ignore','s-ignore'],['baseline','s-baseline'],['devbuy','s-devbuy'],['fast','s-fast'],['spray','s-spray']])
    if (s[k] !== undefined) $('#' + id).value = s[k];
  $('#s-bal').checked = !!s.bal;
}
$('#s-save').onclick = () => {
  localStorage.setItem('kz', JSON.stringify({
    rpc: $('#s-rpc').value, ws: $('#s-ws').value, ignore: $('#s-ignore').value, baseline: $('#s-baseline').value,
    devbuy: $('#s-devbuy').value, fast: $('#s-fast').value, spray: $('#s-spray').value, bal: $('#s-bal').checked,
  }));
  refresh();
};

document.querySelectorAll('#tabs button').forEach((b) => (b.onclick = () => {
  document.querySelectorAll('#tabs button').forEach((x) => x.classList.toggle('on', x === b));
  document.querySelectorAll('main > section').forEach((s) => (s.hidden = s.id !== b.dataset.tab));
}));

function renderFactories(r) {
  const el = $('#factories');
  if (!r.factories.length) { el.innerHTML = '<div class="empty">No factories detected. Scan some creators, or load demo data.</div>'; return; }
  el.innerHTML = r.factories.map((f) => `
    <div class="card"><span class="score" title="heuristic 0-100">${f.score}</span>
      <h2>Factory #${f.id} — ${f.creators.length} dev wallet${f.creators.length > 1 ? 's' : ''}</h2>
      <div>${f.creators.map((c) => `<a href="${solscan(c)}" target="_blank">${addr(c)}</a>`).join(' ')}</div>
      <div class="kv">
        <span><b>${f.coins}</b> coins</span><span><b>${f.graduated}</b> graduated (${(f.grad_rate * 100).toFixed(0)}%, <b>${f.lift.toFixed(0)}×</b> baseline)</span>
        <span><b>${f.script_matches}</b> full-script matches</span>
        <span>avg time to graduate <b>${f.avg_secs_to_graduate == null ? 'n/a' : f.avg_secs_to_graduate.toFixed(0) + 's'}</b></span>
        <span>spray recipients <b>${f.spray_recipients}</b></span>
      </div>
      <div class="kv">
        <span>factory profit <b class="${f.factory_profit_sol >= 0 ? 'pos' : 'neg'}">${fmt(f.factory_profit_sol)} SOL</b></span>
        <span>core insiders <b>${fmt(f.core_insiders.net_sol)}</b> (${f.core_insiders.wallets} wallets)</span>
        <span>funded insiders <b>${fmt(f.funded_insiders.net_sol)}</b> (${f.funded_insiders.wallets})</span>
        <span>creator fees <b>${f.creator_fees_sol.toFixed(2)}</b></span>
      </div>
      <div class="kv"><span><b>${f.victims}</b> victim wallets</span><span><b class="neg">${f.victims_at_loss}</b> got back less than they spent</span><span>total loss <b class="neg">${f.victims_loss_sol.toFixed(2)} SOL</b></span></div>
      ${f.shared_pushers.length ? `<div class="kv"><span>shared pushers: ${f.shared_pushers.map(addr).join(' ')}</span></div>` : ''}
      ${f.funders.length ? `<table><tr><th>Funder</th><th>Wallets topped up</th><th>SOL sent</th><th>Still holds</th></tr>${f.funders.map((x) =>
        `<tr><td><a href="${solscan(x.funder)}" target="_blank">${addr(x.funder)}</a></td><td>${x.wallets_funded}</td><td>${(x.lamports_sent / 1e9).toFixed(1)}</td><td>${x.balance_lamports == null ? '—' : (x.balance_lamports / 1e9).toFixed(1) + ' SOL'}</td></tr>`).join('')}</table>` : ''}
    </div>`).join('');
}
function renderCoins(r) {
  $('#coins').innerHTML = `<table><tr><th>Symbol</th><th>Mint</th><th>Creator</th><th>Grad</th><th>Secs</th><th>Dev buy</th><th>Pusher</th><th>Spray</th><th>Buyers</th><th>Flags</th></tr>${r.coins.map((c) => `<tr>
    <td>${esc(c.symbol)}</td><td>${addr(c.mint)}</td><td>${addr(c.creator)}</td><td>${c.graduated ? '✓' : ''}</td><td>${c.secs_to_graduate ?? ''}</td>
    <td>${c.dev_buy_sol.toFixed(1)}</td><td>${c.pusher ? addr(c.pusher) + ' ' + c.pusher_sol.toFixed(1) : ''}</td>
    <td>${c.spray_recipients ? c.spray_recipients + ' (' + (c.spray_supply_frac * 100).toFixed(0) + '%)' : ''}</td><td>${c.buyers}</td>
    <td>${c.flags.map((f) => `<span class="tag">${f}</span>`).join('')}${c.script_match ? '<span class="tag" style="color:var(--bad)">SCRIPT</span>' : ''}</td></tr>`).join('')}</table>`;
}
function renderCreators(r) {
  $('#creators').innerHTML = `<table><tr><th>Creator</th><th>Coins</th><th>Graduated</th><th>Rate</th><th>vs baseline</th><th>Script</th><th>Factory</th></tr>${r.creators.map((c) => `<tr>
    <td><a href="${solscan(c.creator)}" target="_blank">${addr(c.creator)}</a></td><td>${c.coins}</td><td>${c.graduated}</td><td>${(c.grad_rate * 100).toFixed(1)}%</td>
    <td>${c.lift.toFixed(1)}×</td><td>${c.script_matches}</td><td>${c.factory_id == null ? '' : '#' + c.factory_id}</td></tr>`).join('')}</table>`;
}
function render(r) { renderFactories(r); renderCoins(r); renderCreators(r); }

async function refresh() {
  try { render(await invoke('report', { settings: settings() })); }
  catch (e) { $('#factories').innerHTML = `<div class="empty neg">${esc(e)}</div>`; }
}
$('#refresh').onclick = refresh;
$('#demo').onclick = async () => render(await invoke('demo_report'));

$('#scan-go').onclick = async () => {
  const log = $('#scan-log'); log.textContent = '';
  try {
    const m = await invoke('scan', { kind: $('#scan-kind').value, address: $('#scan-addr').value, settings: settings() });
    log.textContent += m + '\n'; refresh();
  } catch (e) { log.textContent += 'error: ' + e + '\n'; }
};
listen('scan-log', (e) => { $('#scan-log').textContent += e.payload + '\n'; });
$('#live-start').onclick = () => invoke('start_watch', { settings: settings() }).catch((e) => ($('#live-log').textContent += 'error: ' + e + '\n'));
$('#live-stop').onclick = () => invoke('stop_watch');
listen('alert', (e) => {
  const a = e.payload;
  $('#live-log').textContent = `[${a.kind}] ${short(a.creator)} — ${a.message}\n` + $('#live-log').textContent;
});
loadForm(); refresh();
