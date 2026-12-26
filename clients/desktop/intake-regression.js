// Open /intake-regression.html on the Vite development server. This fixture
// supplies the Tauri bridge in memory and never connects to a provider.
const result = document.querySelector('#result');
const now = '2026-01-01T00:00:00Z';
const works = ['a', 'b', 'c', 'd', 'e'].map(id => ({ id, title: `Work ${id.toUpperCase()}`, state: 'interviewing', created_at: now }));
const first = id => ({ id: `first-${id}`, work_id: id, request_id: `first-request-${id}`, content: `First ${id}`, created_at: now });
const turn = (id, state, reply = null) => ({ id: `turn-${id}`, work_id: id, sequence: 1, request_id: `request-${id}`, user_content: `Question ${id}`, assistant_content: reply, state, created_at: now });
let releaseReadiness;
let releaseB;
const readiness = new Promise(resolve => { releaseReadiness = resolve; });
const delayedB = new Promise(resolve => { releaseB = resolve; });
let polls = 0;
let statusCalls = 0;
let bResponses = 0;
let executionReadsB = 0;
let failExecutionC = true;
let executionReadsC = 0;
let firstReadsE = 0;
let timelineReadsE = 0;
let executionReadsE = 0;
let executionInFlight = 0;
let maxExecutionInFlight = 0;
let releaseRefresh;
const delayedRefresh = new Promise(resolve => { releaseRefresh = resolve; });
window.__TAURI_INTERNALS__ = {
  async invoke(command, args = {}) {
    switch (command) {
      case 'work_list': return works;
      case 'work_first_message':
        if (args.id === 'b') { await delayedB; bResponses++; }
        if (args.id === 'e' && ++firstReadsE === 1) {
          await delayedRefresh;
          return { ...first('e'), content: 'Stale first E' };
        }
        return first(args.id);
      case 'work_timeline':
        if (args.id === 'b') { await delayedB; bResponses++; }
        if (args.id === 'd' || (args.id === 'e' && ++timelineReadsE === 1)) throw new Error('fixture saved history failure');
        return args.afterSequence === 0 ? [args.id === 'a' ? turn('a', polls > 1 ? 'completed' : 'pending', polls > 1 ? 'Saved reply A' : null) : turn(args.id, 'completed', `Saved reply ${args.id.toUpperCase()}`)] : [];
      case 'work_intake_status':
        statusCalls++;
        return statusCalls === 1 ? readiness : { configured: true };
      case 'work_execution_record': {
        executionInFlight++;
        maxExecutionInFlight = Math.max(maxExecutionInFlight, executionInFlight);
        try {
          if (args.id === 'b') {
            const read = ++executionReadsB;
            await delayedB;
            bResponses++;
            if (read === 1) return { status: 'completed', events: [{ sequence: 1, kind: 'observation', created_at: now, content: { type: 'ai_message', content: 'Stale execution B' } }] };
          }
          if (args.id === 'c') {
            executionReadsC++;
            if (failExecutionC) throw new Error('fixture execution HTTP 503');
          }
          if (args.id === 'e' && ++executionReadsE === 1) {
            await delayedRefresh;
            return { status: 'completed', events: [{ sequence: 1, kind: 'observation', created_at: now, content: { type: 'ai_message', content: 'Stale execution E' } }] };
          }
          if (args.id !== 'a') return { status: null, events: [] };
          return { status: 'paused', events: [
          { sequence: 1, kind: 'observation', created_at: now, content: { type: 'ai_message', content: 'Execution reply A' } },
          { sequence: 2, kind: 'observation', created_at: now, content: { type: 'tool_result', tool_name: 'read_file', phase: 'finished', content: 'scope file' } },
          { sequence: 3, kind: 'observation', created_at: now, content: { type: 'ask_user_question', questions: [{ id: 'ask-1', question: 'Choose the engagement mode', header: 'Mode', options: [{ label: 'Internal', description: 'Internal only' }], multi_select: true, allow_other: true }] } },
          { sequence: 4, kind: 'observation', created_at: now, content: { type: 'budget', kind: 'budget_usage', spent_usd: '0.35', cap_usd: '0.5', used_pct: '70' } },
          { sequence: 5, kind: 'observation', created_at: now, content: { type: 'subagent_message', agent: 'recon', content: 'Recon specialist reply' } },
          { sequence: 6, kind: 'observation', created_at: now, content: { type: 'status', status: 'paused', kind: 'decepticon.time_window', code: 'BLACKOUT_WINDOW', detail: 'falls inside blackout window' } },
          ] };
        } finally {
          executionInFlight--;
        }
      }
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
const retry = () => [...document.querySelectorAll('button')].find(button => button.textContent === 'Retry').click();
const stalePaints = [];
const observer = new MutationObserver(() => {
  const title = document.querySelector('h1')?.textContent;
  if (title === 'Work A' && ['First b', 'Question b', 'Saved reply B', 'Stale execution B'].some(has)) stalePaints.push('B appeared in A');
  if (title === 'Work E' && ['Stale first E', 'Stale execution E', 'Run completed'].some(has)) stalePaints.push('old E response appeared after refresh');
});
observer.observe(document.querySelector('#root'), { childList: true, subtree: true, characterData: true });

try {
  await import('/src/main.tsx');
  await until(() => document.querySelector('[role="log"]') && has('Question a'), 'initial saved chat');
  await until(() => has('Execution reply A') && has('scope file') && has('Choose the engagement mode') && has('Mode') && has('Internal: Internal only') && has('multi-select') && has('allow other') && has('Recon specialist reply') && has('BLACKOUT_WINDOW') && has('budget 70%') && has('Run paused'), 'execution record content');
  assert(has('Checking AI intake readiness'), 'pending turn must not imply readiness before status arrives');
  assert(polls === 0, 'observation must wait for readiness');
  releaseReadiness({ configured: true });
  await until(() => has('Could not refresh intake'), 'failed observation');
  assert(has('First a') && has('Question a'), 'failed observation discarded saved chat');
  retry();
  assert(has('First a') && has('Question a'), 'retry discarded saved chat');
  await until(() => has('Saved reply A'), 'retry observed saved reply');
  choose('Work B');
  await until(() => document.querySelector('h1')?.textContent === 'Work B' && executionReadsB === 1, 'switch to B with execution read in flight');
  assert(!has('Saved reply A') && !has('Question a') && !has('Execution reply A') && !has('scope file') && !has('Recon specialist reply') && !has('BLACKOUT_WINDOW'), 'old work chat shown after switching');
  choose('Work A');
  await until(() => has('Saved reply A'), 'return to saved A history while B execution is in flight');
  releaseB();
  await until(() => bResponses >= 3 && has('Execution reply A') && has('Choose the engagement mode'), 'late B responses completed');
  assert(!has('Saved reply B') && !has('Question b'), 'late B response contaminated A');

  choose('Work B');
  await until(() => has('First b') && has('Saved reply B'), 'saved history with absent execution');
  assert(!has('Run ') && !has('Could not refresh execution'), 'absent execution must not fabricate a run or error');
  choose('Work C');
  await until(() => has('First c') && has('Saved reply C') && has('fixture execution HTTP 503'), 'execution HTTP failure with readable saved history');
  assert(has('Could not refresh execution') && !has('Run '), 'failed execution must remain an explicit error, not a successful run');
  failExecutionC = false;
  retry();
  assert(has('First c') && has('Saved reply C'), 'execution retry discarded saved history');
  await until(() => executionReadsC >= 2 && !has('Could not refresh execution'), 'execution retry completed and cleared error');
  choose('Work D');
  await until(() => has('Could not read saved history') && has('fixture saved history failure'), 'history failure must remain an error');

  choose('Work E');
  await until(() => has('Could not read saved history') && executionReadsE === 1, 'refresh with old history and execution reads in flight');
  retry();
  await until(() => has('First e') && has('Saved reply E'), 'fresh history on retry');
  releaseRefresh();
  await until(() => executionReadsE >= 2, 'fresh execution after stale request settled');
  await new Promise(resolve => setTimeout(resolve, 0));
  assert(!has('Stale first E') && !has('Stale execution E') && !has('Run completed'), 'stale refresh overwrote current saved history or execution');
  assert(maxExecutionInFlight === 1, 'execution polling overlapped an in-flight read');
  assert(stalePaints.length === 0, stalePaints.join('; '));

  failExecutionC = true;
  choose('Work C');
  await until(() => has('First c') && has('Saved reply C') && has('fixture execution HTTP 503'), 'visible final saved history and execution error');
  result.textContent = 'PASS: synthetic no-provider fixture — saved history with absent/failed execution, explicit retry and history errors, stale selection/refresh isolation, single-flight execution, intake readiness and execution content';
  result.dataset.status = 'pass';
} catch (error) {
  result.textContent = `FAIL: ${error instanceof Error ? error.message : String(error)}`;
  result.dataset.status = 'fail';
  console.error(error);
} finally {
  observer.disconnect();
}
