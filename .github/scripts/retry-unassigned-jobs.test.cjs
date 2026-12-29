const assert = require('node:assert/strict');
const test = require('node:test');
const retry = require('./retry-unassigned-jobs.cjs');

const repo = { owner: 'owner', repo: 'project' };
const repository = { id: 1, default_branch: 'main' };
const run = {
  id: 12, run_attempt: 1, workflow_id: 7, path: '.github/workflows/test.yml',
  status: 'completed', event: 'schedule', created_at: new Date().toISOString(),
  head_repository: repository, head_branch: 'main', head_sha: 'abc', pull_requests: [],
};
const job = {
  id: 30, name: 'Test', run_id: 12, run_attempt: 1, head_sha: 'abc',
  status: 'completed', conclusion: 'cancelled', runner_id: null, runner_name: '',
  labels: ['ubuntu-latest'], steps: [],
  created_at: '2026-01-01T00:00:00Z', completed_at: '2026-01-01T00:10:00Z',
};
const failure = {
  path: '.github', annotation_level: 'failure',
  message: 'The job was not acquired by Runner of type hosted even after multiple attempts.',
};

function fixture(parent = run, jobs = [job]) {
  const reruns = [];
  const messages = [];
  const context = { repo, eventName: 'workflow_run', payload: { repository, workflow_run: parent } };
  const actions = {
    getWorkflowRun: () => ({ data: parent }),
    getWorkflow: () => ({ data: { state: 'active', path: parent.path } }),
    listJobsForWorkflowRun: () => jobs,
    reRunJobForWorkflowRun: params => reruns.push(params),
  };
  const rest = {
    actions,
    checks: { listAnnotations: () => [failure] },
    git: { getRef: () => ({ data: { object: { sha: 'abc' } } }) },
    pulls: { list: () => [] },
    repos: {},
  };
  const github = {
    rest,
    paginate: (endpoint, params, map) => map ? map(endpoint(params)) : endpoint(params),
  };
  const core = { info: message => messages.push(message) };
  return { context, rest, reruns, messages, execute: () => retry({ github, context, core }) };
}

test('checks the original annotation and retries only the earliest eligible current job', async () => {
  const copied = { ...job, id: 42, run_attempt: 2, created_at: '2026-01-01T01:00:00Z' };
  const later = { ...copied, id: 41, name: 'Build', completed_at: '2026-01-01T01:10:00Z' };
  const f = fixture({ ...run, run_attempt: 2 }, [later, copied]);
  f.rest.actions.listJobsForWorkflowRunAttempt = () => [job];
  f.rest.checks.listAnnotations = ({ check_run_id }) => check_run_id === 30 ? [failure] : [];
  await f.execute();
  assert.deepEqual(f.reruns, [{ ...repo, job_id: 42 }]);
});

test('rejects assigned, ambiguous, and manually cancelled jobs', async () => {
  const f = fixture(run, [
    { ...job, id: 1, runner_id: 123 },
    { ...job, id: 2, name: 'Build' },
    { ...job, id: 3, name: 'Build' },
    { ...job, id: 4, name: 'Lint' },
  ]);
  f.rest.checks.listAnnotations = ({ check_run_id }) =>
    check_run_id === 4 ? [failure, { message: 'Cancelled by user' }] : [failure];
  await f.execute();
  assert.deepEqual(f.reruns, []);
});

test('discards a selection when another attempt starts', async () => {
  const f = fixture();
  let attempt = 0;
  f.rest.actions.getWorkflowRun = () => ({ data: { ...run, run_attempt: ++attempt } });
  await f.execute();
  assert.deepEqual(f.reruns, []);
});

test('a release tag must still point to the selected commit at submission', async () => {
  const f = fixture({ ...run, event: 'push', path: '.github/workflows/release.yml', head_branch: 'v1' });
  const tags = ['abc', 'def'];
  f.rest.repos.getCommit = ({ ref }) => {
    assert.equal(ref, 'refs/tags/v1');
    return { data: { sha: tags.shift() } };
  };
  await f.execute();
  assert.deepEqual(tags, []);
  assert.deepEqual(f.reruns, []);
});

test('surfaces release tag lookup failures', async () => {
  const f = fixture({ ...run, event: 'push', path: '.github/workflows/release.yml', head_branch: 'v1' });
  f.rest.repos.getCommit = () => { throw new Error('HTTP 503'); };
  await assert.rejects(f.execute(), /HTTP 503/);
  assert.deepEqual(f.reruns, []);
});

test('dry run finds a PR commit beyond 250 and reuses the comparison', async () => {
  const f = fixture(run, [{ ...job, head_sha: 'target' }]);
  f.context.eventName = 'workflow_dispatch';
  f.context.payload = { repository, inputs: { dry_run: 'true' } };
  f.rest.pulls.list = () => [{ number: 7, base: { sha: 'abc' }, head: { repo: repository, sha: 'tip' } }];
  const comparisons = [];
  f.rest.repos.compareCommitsWithBasehead = ({ basehead }) => {
    comparisons.push(basehead);
    const commits = Array.from({ length: 250 }, (_, i) => ({ sha: String(i) }));
    return { data: { commits: [...commits, { sha: 'target' }, { sha: 'tip' }] } };
  };
  f.rest.actions.listWorkflowRunsForRepo = ({ head_sha }) =>
    head_sha === 'target' ? [{ ...run, event: 'pull_request', head_sha }] : [];
  f.rest.actions.listWorkflowRuns = () => [];
  await f.execute();
  assert.deepEqual(comparisons, ['abc...tip']);
  assert.deepEqual(f.messages, ['Would retry job 30 (run 12, attempt 1, original job 30)']);
  assert.deepEqual(f.reruns, []);
});

test('skips only the bsdtar platforms with existing artifacts', async () => {
  const f = fixture({ ...run, path: '.github/workflows/bsdtar-compat.yml' }, [
    { ...job, id: 32, name: 'Test (macos)' },
    { ...job, id: 31, name: 'Test (ubuntu)' },
  ]);
  f.rest.actions.listWorkflowRunArtifacts = () => [{ name: 'bsdtar-test-artifacts-ubuntu' }];
  await f.execute();
  assert.deepEqual(f.reruns, [{ ...repo, job_id: 32 }]);
});

test('semver cannot edit labels when a different PR still has the old head', async () => {
  const f = fixture({
    ...run, event: 'pull_request', path: '.github/workflows/semver-checks.yml',
    pull_requests: [{ number: 42, head: { sha: 'abc' } }],
  });
  f.rest.pulls.list = () => [
    { number: 42, head: { repo: repository, sha: 'def' } },
    { number: 43, head: { repo: repository, sha: 'abc' } },
  ];
  await f.execute();
  assert.deepEqual(f.reruns, []);
});
