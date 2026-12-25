// Open /intake-regression.html on the Vite development server. This fixture
// supplies the Tauri bridge in memory and never connects to a provider.
const result = document.querySelector('#result');
const now = '2026-01-01T00:00:00Z';
const works = ['a', 'b'].map(id => ({ id, title: `Work ${id.toUpperCase()}`, state: 'interviewing', created_at: now }));
const first = id => ({ id: `first-${id}`, work_id: id, request_id: `first-request-${id}`, content: `First ${id}`, created_at: now });
const turn = (id, state, reply = null) => ({ id: `turn-${id}`, work_id: id, sequence: 1, request_id: `request-${id}`, user_content: `Question ${id}`, assistant_content: reply, state, created_at: now });
let releaseReadiness;
let releaseB;
const readiness = new Promise(resolve => { releaseReadiness = resolve; });
const delayedB = new Promise(resolve => { releaseB = resolve; });
let polls = 0;
let statusCalls = 0;
let bResponses = 0;
window.__TAURI_INTERNALS__ = {
  async invoke(command, args = {}) {
    switch (command) {
      case 'work_list': return works;
      case 'work_first_message':
        if (args.id === 'b') { await delayedB; bResponses++; }
        return first(args.id);
      case 'work_timeline':
        if (args.id === 'b') { await delayedB; bResponses++; }
        return args.afterSequence === 0 ? [args.id === 'a' ? turn('a', polls > 1 ? 'completed' : 'pending', polls > 1 ? 'Saved reply A' : null) : turn('b', 'completed', 'Saved reply B')] : [];
      case 'work_intake_status':
        statusCalls++;
        return statusCalls === 1 ? readiness : { configured: true };
      case 'work_execution_record':
        if (args.id !== 'a') return { status: null, events: [] };
        return { status: 'paused', events: [
          { sequence: 1, kind: 'observation', created_at: now, content: { type: 'ai_message', content: 'Execution reply A' } },
          { sequence: 2, kind: 'observation', created_at: now, content: { type: 'tool_result', tool_name: 'read_file', phase: 'finished', content: 'scope file' } },
          { sequence: 3, kind: 'observation', created_at: now, content: { type: 'ask_user_question', questions: [{ id: 'ask-1', question: 'Choose the engagement mode', header: 'Mode', options: [{ label: 'Internal', description: 'Internal only' }], multi_select: true, allow_other: true }] } },
          { sequence: 4, kind: 'observation', created_at: now, content: { type: 'budget', kind: 'budget_usage', spent_usd: '0.35', cap_usd: '0.5', used_pct: '70' } },
          { sequence: 5, kind: 'observation', created_at: now, content: { type: 'subagent_message', agent: 'recon', content: 'Recon specialist reply' } },
          { sequence: 6, kind: 'observation', created_at: now, content: { type: 'status', status: 'paused', kind: 'decepticon.time_window', code: 'BLACKOUT_WINDOW', detail: 'falls inside blackout window' } },
        ] };
      case 'work_intake_turn':
        polls++;
        if (polls === 1) throw new Error('fixture observation failure');
        return turn('a', 'completed', 'Saved reply A');
      default: throw new Error(`Unexpected fixture command: ${command}`);
    }
  },
};
localStorage.setItem('decepticon-desktop-selected-work-v1', 'a');
localStorage.removeItem('decepticon-desktop-work-drafts-v1');

function assert(condition, detail) { if (!condition) throw new Error(detail); }
async function until(predicate, detail) {
  const deadline = performance.now() + 8000;
  while (!predicate()) {
    if (performance.now() > deadline) throw new Error(`Timed out: ${detail}`);
    await new Promise(resolve => setTimeout(resolve, 20));
  }
}
const log = () => document.querySelector('[role="log"]').textContent;
const has = text => log()?.includes(text);
const choose = title => document.querySelector(`nav[aria-label="Engagements"] button[title="${title}"]`).click();

try {
  await import('/src/main.tsx');
  await until(() => document.querySelector('[role="log"]') && has('Question a'), 'initial saved chat');
  await until(() => has('Execution reply A') && has('scope file') && has('Choose the engagement mode') && has('Mode') && has('Internal: Internal only') && has('multi-select') && has('allow other') && has('Recon specialist reply') && has('BLACKOUT_WINDOW') && has('budget 70%') && has('Run paused'), 'execution record content');
  assert(has('Checking AI intake readiness'), 'pending turn must not imply readiness before status arrives');
  assert(polls === 0, 'observation must wait for readiness');
  releaseReadiness({ configured: true });
  await until(() => has('Could not refresh intake'), 'failed observation');
  assert(has('First a') && has('Question a'), 'failed observation discarded saved chat');
  [...document.querySelectorAll('button')].find(button => button.textContent === 'Retry').click();
  assert(has('First a') && has('Question a'), 'retry discarded saved chat');
  await until(() => has('Saved reply A'), 'retry observed saved reply');
  choose('Work B');
  await until(() => document.querySelector('h1')?.textContent === 'Work B', 'switch to B');
  assert(!has('Saved reply A') && !has('Question a') && !has('Execution reply A') && !has('scope file') && !has('Recon specialist reply') && !has('BLACKOUT_WINDOW'), 'old work chat shown after switching');
  choose('Work A');
  await until(() => has('Saved reply A') && has('Execution reply A') && has('Choose the engagement mode'), 'return to A');
  releaseB();
  await until(() => bResponses >= 2, 'late B responses completed');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert(!has('Saved reply B') && !has('Question b'), 'late B response contaminated A');
  result.textContent = 'PASS: late readiness, observation retry preserving chat, execution-record content, and stale work replies';
  result.dataset.status = 'pass';
} catch (error) {
  result.textContent = `FAIL: ${error instanceof Error ? error.message : String(error)}`;
  result.dataset.status = 'fail';
  console.error(error);
}
