// Makes the file behind Trending, Popular and New in the Marketplace, and the star counts the
// next days compare with.

const DAY = 86_400_000;
const WEEK = 7;

const dayBefore = (today, days) =>
  new Date(Date.parse(today) - days * DAY).toISOString().slice(0, 10);

/** The repositories named by exactly one item: the stars of a shared one belong to none. */
function ownRepositories(items) {
  const uses = new Map();
  for (const { repository } of items) {
    if (repository) uses.set(repository, (uses.get(repository) ?? 0) + 1);
  }
  return [...uses].filter(([, count]) => count === 1).map(([repository]) => repository);
}

/**
 * `stars` holds today's count of each repository that answered; `history` the counts of earlier
 * days. `newStars` stays null until there is a count from a week ago, one missed day allowed.
 */
function buildStats(items, stars, history, today) {
  const own = new Set(ownRepositories(items));
  const nextHistory = {};
  for (const repository of own) {
    const days = { ...history[repository] };
    if (stars[repository] !== undefined) days[today] = stars[repository];
    const kept = Object.entries(days).filter(
      ([day]) => day >= dayBefore(today, WEEK + 1) && day <= today,
    );
    if (kept.length > 0) nextHistory[repository] = Object.fromEntries(kept);
  }
  const listed = {};
  for (const { id, repository, addedAt } of items) {
    const count = own.has(repository) ? stars[repository] : undefined;
    const days = nextHistory[repository] ?? {};
    const before = days[dayBefore(today, WEEK)] ?? days[dayBefore(today, WEEK + 1)];
    listed[id] = {
      stars: count ?? null,
      newStars:
        count === undefined || before === undefined ? null : Math.max(0, count - before),
      addedAt,
    };
  }
  return { stats: { version: 1, updatedAt: today, items: listed }, history: nextHistory };
}

const BRANCH = "marketplace-stats";

/** Run by the workflow with the `github` and `context` of actions/github-script. */
async function publish({ github, context, core, items }) {
  const { owner, repo } = context.repo;
  const ignoreMissing = (error) => {
    if (error.status === 404) return undefined;
    throw error;
  };

  const stars = {};
  for (const repository of ownRepositories(items)) {
    const [itemOwner, itemRepo] = repository.split("/");
    try {
      const { data } = await github.rest.repos.get({ owner: itemOwner, repo: itemRepo });
      stars[repository] = data.stargazers_count;
    } catch (error) {
      core.warning(`${repository}: ${error.message}`);
    }
  }
  if (Object.keys(stars).length === 0) throw new Error("GitHub gave no star counts.");

  const before = await github.rest.repos
    .getContent({ owner, repo, path: "history.json", ref: BRANCH })
    .catch(ignoreMissing);
  const history = before
    ? JSON.parse(Buffer.from(before.data.content, "base64").toString("utf8"))
    : {};
  const today = new Date().toISOString().slice(0, 10);
  const built = buildStats(items, stars, history, today);

  // One commit without a parent, so the branch never grows.
  const file = (path, value) => ({
    path,
    mode: "100644",
    type: "blob",
    content: `${JSON.stringify(value)}\n`,
  });
  const tree = await github.rest.git.createTree({
    owner,
    repo,
    tree: [file("stats.json", built.stats), file("history.json", built.history)],
  });
  const commit = await github.rest.git.createCommit({
    owner,
    repo,
    message: `Marketplace stars of ${today}`,
    tree: tree.data.sha,
    parents: [],
  });
  const sha = commit.data.sha;
  const exists = await github.rest.git
    .getRef({ owner, repo, ref: `heads/${BRANCH}` })
    .catch(ignoreMissing);
  if (exists) {
    await github.rest.git.updateRef({ owner, repo, ref: `heads/${BRANCH}`, sha, force: true });
  } else {
    await github.rest.git.createRef({ owner, repo, ref: `refs/heads/${BRANCH}`, sha });
  }
}

module.exports = { buildStats, ownRepositories, publish };
