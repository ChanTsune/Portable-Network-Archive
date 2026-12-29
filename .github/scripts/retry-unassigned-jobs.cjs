const { isDeepStrictEqual } = require('node:util');

const workflows = new Set([
  'actions-lint', 'bench', 'bsdtar-compat', 'codeql', 'doc-check', 'format', 'fuzz',
  'release', 'rust-clippy', 'semver-checks', 'test', 'tier3', 'vm', 'webassembly',
].map(name => `.github/workflows/${name}.yml`));

function isReleasePush(run) {
  return run.path === '.github/workflows/release.yml' && run.event === 'push';
}

function eligibleRun(run, repoId, cutoff) {
  // GitHub allows 50 reruns after the original attempt, shared by all jobs.
  return run.head_repository?.id === repoId && run.status === 'completed' &&
    run.run_attempt >= 1 && run.run_attempt <= 50 && run.created_at > cutoff &&
    ['push', 'pull_request', 'schedule', 'workflow_dispatch'].includes(run.event) &&
    workflows.has(run.path);
}

function runnerless(job) {
  return [null, 0].includes(job.runner_id) && [null, ''].includes(job.runner_name) &&
    job.steps?.length === 0 && job.labels?.length > 0 && job.completed_at &&
    job.status === 'completed' && ['cancelled', 'timed_out'].includes(job.conclusion);
}

function sameJob(a, b) {
  return a.name === b.name && isDeepStrictEqual(a.labels.toSorted(), b.labels.toSorted());
}

function allocationFailed(annotations) {
  const unavailable = /^The job was not acquired by Runner of type hosted even after multiple attempts\.?$/;
  const timeout = /^The job has exceeded the maximum execution time while awaiting a runner for \d+h\d+m\d+s\.?$/;
  const cancelled = /manual|concurrency|superseded|higher priority|operation was cancell?ed|cancell?ed by/i;
  return annotations.some(({ path, annotation_level, message }) =>
    path === '.github' && annotation_level === 'failure' && (unavailable.test(message) || timeout.test(message))
  ) && !annotations.some(({ message }) => cancelled.test(message));
}

module.exports = async function retry({ github, context, core }) {
  const { repo, payload } = context;
  const { id: repoId, default_branch: defaultBranch } = payload.repository;
  const { actions, checks, git, pulls, repos } = github.rest;
  const dryRun = context.eventName === 'workflow_dispatch' && payload.inputs?.dry_run !== 'false';
  const cutoff = new Date(Date.now() - 30 * 86_400_000).toISOString().replace(/\.\d+Z$/, 'Z');

  const list = (endpoint, params) => github.paginate(endpoint, { ...repo, per_page: 100, ...params });
  const getRun = async run_id => (await actions.getWorkflowRun({ ...repo, run_id })).data;
  const getMain = async () => (await git.getRef({ ...repo, ref: `heads/${defaultBranch}` })).data.object.sha;

  async function openPulls() {
    const open = await list(pulls.list, { state: 'open' });
    return open.filter(pr => pr.head.repo?.id === repoId);
  }

  // Only immutable SHA pairs can be reused when rechecking a PR before a rerun.
  const comparisons = new Map();
  async function commits(pr) {
    const basehead = `${pr.base.sha}...${pr.head.sha}`;
    if (!comparisons.has(basehead)) {
      // The PR commits endpoint stops at 250 even with pagination.
      const shas = await github.paginate(repos.compareCommitsWithBasehead,
        { ...repo, basehead, per_page: 100 }, ({ data }) => data.commits.map(c => c.sha));
      comparisons.set(basehead, new Set(shas));
    }
    return comparisons.get(basehead);
  }

  async function matchingPulls(sha) {
    const open = await openPulls();
    const matches = new Map();
    for (const pr of open) {
      if (pr.head.sha === sha) matches.set(pr.number, sha);
    }
    if (matches.size) return matches;
    for (const pr of open) {
      if ((await commits(pr)).has(sha)) matches.set(pr.number, pr.head.sha);
    }
    return matches;
  }

  async function hasRef(ref) {
    const { data } = await git.listMatchingRefs({ ...repo, ref });
    return data.some(item => item.ref === `refs/${ref}`);
  }

  // Return the refs that qualify this run, so a change invalidates the selection.
  async function source(run) {
    const { head_sha: sha, head_branch: branch, event } = run;
    if (isReleasePush(run)) {
      if (!branch) return;
      const { data } = await repos.getCommit({ ...repo, ref: `refs/tags/${branch}` });
      return data.sha === sha ? sha : undefined;
    }

    const main = await getMain();
    if (event === 'schedule' || event === 'workflow_dispatch') {
      return sha === main && branch === defaultBranch ? main : undefined;
    }

    if (event === 'push') {
      if (!branch || await hasRef(`tags/${branch}`)) return;
      const linked = run.pull_requests?.some(({ head }) =>
        head.ref === branch && head.sha === sha && head.repo?.id === repoId);
      if (!linked && !(await hasRef(`heads/${branch}`))) return;
      if (sha === main) return main;
    }

    const members = await matchingPulls(sha);
    if (!members.size) return;
    if (event === 'pull_request' && run.path === '.github/workflows/semver-checks.yml') {
      // Only the current PR head may edit its labels.
      if (run.pull_requests?.length !== 1) return;
      const [pr] = run.pull_requests;
      if (pr.head.sha !== sha || members.get(pr.number) !== sha) return;
    }
    return { main, members };
  }

  async function originalJob(job, attempts) {
    let origin = job;
    // Copied rows completed before they were created. Trace them to the annotated job.
    while (origin.created_at > origin.completed_at) {
      const attempt = origin.run_attempt - 1;
      if (attempt < 1) return;
      if (!attempts.has(attempt)) {
        attempts.set(attempt, await list(actions.listJobsForWorkflowRunAttempt,
          { run_id: job.run_id, attempt_number: attempt }));
      }
      const matches = attempts.get(attempt).filter(previous =>
        runnerless(previous) && previous.run_attempt === attempt && previous.head_sha === job.head_sha &&
        previous.completed_at === job.completed_at && previous.conclusion === job.conclusion && sameJob(previous, job));
      if (matches.length !== 1) return;
      origin = matches[0];
    }
    return origin;
  }

  async function selectJob(run) {
    const run_id = run.id;
    const jobs = await list(actions.listJobsForWorkflowRun, { run_id, filter: 'latest' });
    if (!jobs.every(job => job.status === 'completed' && job.run_attempt === run.run_attempt &&
        job.head_sha === run.head_sha)) return;
    const candidates = jobs.filter(runnerless).sort((a, b) =>
      a.completed_at.localeCompare(b.completed_at) || a.id - b.id);
    if (!candidates.length) return;

    const { data: workflow } = await actions.getWorkflow({ ...repo, workflow_id: run.workflow_id });
    if (workflow.state !== 'active' || workflow.path !== run.path) return;

    const attempts = new Map();
    let artifacts;
    for (const job of candidates) {
      if (jobs.some(other => other.id !== job.id && sameJob(other, job))) continue;
      const original = await originalJob(job, attempts);
      if (!original) continue;
      const annotations = await list(checks.listAnnotations, { check_run_id: original.id });
      if (!allocationFailed(annotations)) continue;

      if (run.path === '.github/workflows/fuzz.yml') {
        const crashes = await list(actions.listWorkflowRunArtifacts, { run_id });
        if (crashes.length) return;
      }
      if (run.path === '.github/workflows/bsdtar-compat.yml') {
        artifacts ??= await list(actions.listWorkflowRunArtifacts, { run_id });
        const platform = job.name.split('(').at(-1).replace(/\)$/, '');
        if (artifacts.some(a => a.name === `bsdtar-test-artifacts-${platform}`)) continue;
      }
      return { job, original };
    }
  }

  async function retryRun(run) {
    if (!eligibleRun(run, repoId, cutoff)) return;
    const selected = await selectJob(run);
    if (!selected) return;
    const refs = await source(run);
    if (!refs) return;

    const { job, original } = selected;
    if (dryRun) {
      core.info(`Would retry job ${job.id} (run ${run.id}, attempt ${run.run_attempt}, original job ${original.id})`);
      return;
    }

    if (!isDeepStrictEqual(refs, await source(run))) return;
    const current = await getRun(run.id);
    if (current.status !== 'completed' || current.run_attempt !== run.run_attempt ||
        current.head_sha !== run.head_sha || current.head_branch !== run.head_branch ||
        current.path !== run.path) return;
    await actions.reRunJobForWorkflowRun({ ...repo, job_id: job.id });
  }

  async function completedRuns(endpoint, params) {
    const runs = await list(endpoint, { ...params, status: 'completed', created: `>=${cutoff}` });
    if (runs.length >= 1000) throw new Error('Incomplete workflow runs');
    return runs;
  }

  if (payload.workflow_run) {
    const run = await getRun(payload.workflow_run.id);
    if (run.run_attempt === payload.workflow_run.run_attempt) await retryRun(run);
    return;
  }

  const shas = new Set([await getMain()]);
  for (const pr of await openPulls()) {
    for (const sha of await commits(pr)) shas.add(sha);
  }
  for (const head_sha of shas) {
    const runs = await completedRuns(actions.listWorkflowRunsForRepo, { head_sha });
    for (const run of runs) {
      if (!isReleasePush(run)) await retryRun(run);
    }
  }
  // A release tag can remain current after main has advanced.
  const releases = await completedRuns(actions.listWorkflowRuns, { workflow_id: 'release.yml', event: 'push' });
  for (const run of releases) await retryRun(run);
};
