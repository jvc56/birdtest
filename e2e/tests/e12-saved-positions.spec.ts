import { test, expect, devices } from '@playwright/test';
import { AdminApi, waitUntilSettled } from '../lib/api';
import { ADMIN_STATE, SEEDED_DATA, env } from '../lib/env';

test.use({ storageState: ADMIN_STATE });

/**
 * E-12: a games job made through the form with "Position Recorder"
 * ticked shows anyone, signed in or not, one saved position at a time on its
 * board -- a random one, or one of a rack's. The fake workers play synthetic games, 18 to 26 turns each, whose
 * positions are real boards: tiles, both racks, and the play before.
 */
let api: AdminApi;
let jobId: string;

test.beforeAll(async ({ browser, playwright }) => {
  api = await AdminApi.open();
  const suffix = crypto.randomUUID().slice(0, 8);
  const [a, b] = [`e12-a-${suffix}`, `e12-b-${suffix}`];
  // Two simmers, so every position -- either player's turn -- was simulated:
  // the fake workers shape a position as its mover's config would, as MAGPIE
  // does, and a static player's carries no simulation statistics.
  await api.createSimConfig(a);
  await api.createSimConfig(b);

  const admin = await browser.newContext({ storageState: ADMIN_STATE });
  const form = await admin.newPage();
  await form.goto('/admin/jobs/new');
  await form.getByLabel('Job Title').fill(`e12 saved positions ${suffix}`);
  await form.getByLabel('Job Type').selectOption({ label: 'Games' });
  const letterdist = form.getByLabel('Letter Distribution');
  const fixtureBag = letterdist.locator('option', { hasText: `english_fixture (${SEEDED_DATA},` });
  await letterdist.selectOption((await fixtureBag.getAttribute('value'))!);
  const layout = form.getByLabel('Board', { exact: true });
  const board = layout.locator('option', { hasText: `standard15 (${SEEDED_DATA},` });
  await layout.selectOption((await board.getAttribute('value'))!);
  // Two players ticked: one job between them.
  await form.getByLabel(a, { exact: true }).check();
  await form.getByLabel(b, { exact: true }).check();
  await expect(form.getByTestId('matchups')).toContainText('2 players → 1 job');
  await form.getByLabel('Games Per Task').fill('2');
  // No match test, the form's default: the job plays its four games and stops.
  await expect(form.getByLabel('Significance Test')).not.toBeChecked();
  await expect(form.getByLabel('Minimum Games')).toHaveCount(0);
  await form.getByLabel('Games To Play').fill('4');
  await form.getByLabel('Position Recorder').check();
  await form.getByRole('button', { name: 'Create job' }).click();
  // A games or pairs job is started from the allocation page, which marks it new.
  await expect(form).toHaveURL(/\/admin\/allocation\?new=[0-9a-f-]{36}$/);
  jobId = new URL(form.url()).searchParams.get('new')!;
  await admin.close();
  await api.allocate(jobId, 10);

  const request = await playwright.request.newContext({ baseURL: env.baseURL });
  await waitUntilSettled(request, jobId);
  await request.dispose();
});

test.afterAll(async () => {
  await api.dispose();
});

test('E-12: anyone draws saved positions at random and searches them by rack', async ({ page, browser }) => {
  // No account is needed: a signed-out visitor sees a position too.
  const signedOut = await browser.newContext({ storageState: { cookies: [], origins: [] } });
  const visitor = await signedOut.newPage();
  await visitor.goto(`/jobs/${jobId}`);
  await expect(visitor.getByTestId('saved-position')).toBeVisible();
  await signedOut.close();

  await page.goto(`/jobs/${jobId}`);
  await expect(page.getByRole('heading', { name: 'Saved positions', exact: true })).toBeVisible();
  const shown = page.getByTestId('saved-position');
  const board = page.getByTestId('board');
  await expect(shown).toBeVisible();

  // A position after a play, rather than an opening turn's empty board or
  // one after an exchange -- and not the second turn's either, whose only
  // tiles are the opening play's: tiles are down, and only the play's are
  // outlined.
  await expect(async () => {
    const outlined = await board.locator('.tile.last').count();
    const tiles = await board.locator('.tile').count();
    if (!outlined || tiles <= outlined) {
      await page.getByRole('button', { name: 'Random position' }).click();
    }
    expect(outlined).toBeGreaterThan(0);
    expect(tiles).toBeGreaterThan(outlined);
  }).toPass({ timeout: 30_000 });
  await expect(board.locator('.tile.last').first()).toBeVisible();
  await expect(shown).toContainText('after');
  // Both racks and scores, the player to move marked, and the ranked moves.
  await expect(shown.getByTestId('rack')).toHaveCount(2);
  await expect(shown.getByTestId('score')).toHaveCount(2);
  await expect(shown.getByText('to move', { exact: true })).toHaveCount(1);
  const moves = shown.getByTestId('position-moves');
  expect(await moves.locator('tbody tr').count()).toBeGreaterThan(0);
  // Both players simulate: each move's win percentage and its first two
  // plies' statistics, the reply's first.
  await expect(moves.locator('thead th')).toContainText(['Move', 'Leave', 'Win %', 'P1-S', 'P1-BP', 'P2-S', 'P2-BP']);
  // The move played from here: named, tinted in the list (no tag, only words
  // for a screen reader), and -- unless it
  // was a pass or an exchange -- drawn where it goes, apart from the tiles
  // already down. No CGP text under the board.
  const played = (await shown.getByTestId('played-move').innerText()).trim();
  expect(played.length).toBeGreaterThan(0);
  await expect(shown.locator('tr[data-played]')).toHaveCount(1);
  await expect(shown.locator('tr[data-played] .sr-only')).toHaveText('(played)');
  if (!/^(pass|\(exch )/.test(played)) {
    expect(await board.locator('.played').count()).toBeGreaterThan(0);
  }
  await expect(shown.locator('[title="CGP"]')).toHaveCount(0);

  // Search for the rack on the board, typed in lower case and backwards:
  // what comes back holds it.
  const rack = (await shown.getByTestId('position-rack').innerText()).trim();
  await page.getByLabel('Rack').fill([...rack.toLowerCase()].reverse().join(''));
  await page.getByRole('button', { name: 'Search' }).click();
  await expect(page.getByText(`Position 1 with the rack ${rack}`)).toBeVisible();
  await expect(shown.getByTestId('position-rack')).toHaveText(rack);
  await expect(board).toBeVisible();
  const searching = page.getByTestId('rack-search');
  const next = searching.getByRole('button', { name: 'Next match', exact: true });
  if (await next.isVisible()) {
    await next.click();
    await expect(page.getByText(`Position 2 with the rack ${rack}`)).toBeVisible();
    await expect(shown.getByTestId('position-rack')).toHaveText(rack);
    await searching.getByRole('button', { name: 'Previous match', exact: true }).click();
    await expect(page.getByText(`Position 1 with the rack ${rack}`)).toBeVisible();
  }

  await page.getByLabel('Rack').fill('QQQQQQQ');
  await page.getByRole('button', { name: 'Search' }).click();
  await expect(page.getByText('No saved position has the rack QQQQQQQ.')).toBeVisible();
  await expect(shown).toHaveCount(0);
});

/**
 * E-12c: a game is stepped through from its first saved turn to its last, by
 * the buttons under the search and by the arrow keys, on one request a game.
 */
test('E-12c: anyone opens a random game and steps through it', async ({ browser }) => {
  const signedOut = await browser.newContext({ storageState: { cookies: [], origins: [] } });
  const page = await signedOut.newPage();
  const fetched: string[] = [];
  page.on('request', (request) => {
    const { pathname } = new URL(request.url());
    if (pathname.startsWith(`/api/jobs/${jobId}/games/`)) fetched.push(pathname);
  });
  await page.goto(`/jobs/${jobId}`);
  const steps = page.getByTestId('game-steps');
  const turn = page.getByTestId('game-turn');
  const step = (name: string) => steps.getByRole('button', { name, exact: true });
  const board = page.getByTestId('board');
  await expect(steps).toBeVisible();

  // A random game opens at its first turn, on an empty board but for the
  // move about to be played, and says how long the game is.
  await page.getByRole('button', { name: 'Random game' }).click();
  await expect(turn).toHaveText(/^Turn 1 of \d+$/);
  const last = Number((await turn.innerText()).split(' ').pop());
  expect(last).toBeGreaterThanOrEqual(18);
  expect(last).toBeLessThanOrEqual(26);
  await expect(board.locator('.tile:not(.played)')).toHaveCount(0);
  await expect(step('Go to start')).toBeDisabled();
  await expect(step('Previous turn')).toBeDisabled();

  await step('Next turn').click();
  await expect(turn).toHaveText(`Turn 2 of ${last}`);
  await page.keyboard.press('ArrowRight');
  await expect(turn).toHaveText(`Turn 3 of ${last}`);
  await page.keyboard.press('ArrowLeft');
  await expect(turn).toHaveText(`Turn 2 of ${last}`);
  await step('Go to end').click();
  await expect(turn).toHaveText(`Turn ${last} of ${last}`);
  await expect(step('Next turn')).toBeDisabled();
  await expect(step('Go to end')).toBeDisabled();
  await step('Previous turn').click();
  await expect(turn).toHaveText(`Turn ${last - 1} of ${last}`);
  // A button that has nowhere further to go keeps the keyboard's focus, and
  // pressing it again does nothing.
  await step('Next turn').focus();
  for (let press = 0; press < 2; press++) {
    await page.keyboard.press('Enter');
    await expect(turn).toHaveText(`Turn ${last} of ${last}`);
    await expect(step('Next turn')).toBeDisabled();
    await expect(step('Next turn')).toBeFocused();
  }
  await step('Go to start').click();
  await expect(turn).toHaveText(`Turn 1 of ${last}`);
  // An arrow in the rack box moves its cursor, not the game.
  await page.getByLabel('Rack').fill('AB');
  await page.getByLabel('Rack').press('ArrowRight');
  await expect(turn).toHaveText(`Turn 1 of ${last}`);
  // The whole game came with the first click.
  expect(fetched).toEqual([`/api/jobs/${jobId}/games/random`]);

  // From a random position, which does not know its game's length yet, the
  // first step fetches the game it is in.
  await page.reload();
  await expect(turn).toHaveText(/^Turn \d+$/);
  await step('Go to end').click();
  await expect(turn).toHaveText(/^Turn (\d+) of \1$/);
  expect(fetched).toHaveLength(2);
  expect(fetched[1]).toMatch(/\/games\/[0-9a-f-]{36}\/\d+$/);
  await signedOut.close();
});

test('E-12b: the board fits a phone', async ({ browser }) => {
  const phone = await browser.newContext({ ...devices['Pixel 5'], storageState: ADMIN_STATE });
  const page = await phone.newPage();
  await page.goto(`/jobs/${jobId}`);
  await expect(page.getByTestId('board')).toBeVisible();
  const screen = page.viewportSize()!.width;
  expect(screen).toBeLessThan(400);
  // The board shrinks to the screen rather than pushing the page sideways.
  const box = (await page.getByTestId('board').boundingBox())!;
  expect(box.x + box.width).toBeLessThanOrEqual(screen);
  const scrollWidth = await page.evaluate(() => document.documentElement.scrollWidth);
  expect(scrollWidth, 'page is wider than the screen').toBeLessThanOrEqual(screen);
  // The rack tiles shrink to fit and stay square: stretched to the line's
  // height while their width shrank, they were rectangles.
  const tile = (await page.locator('[data-testid="rack"] .rack-tile').first().boundingBox())!;
  expect(Math.abs(tile.width - tile.height), `${tile.width} x ${tile.height}`).toBeLessThan(1);
  await phone.close();
});

/**
 * E-12d: a rack that only a pair's second game holds is found on that game's
 * board, not on the first's beside it.
 */
test("E-12d: a rack search of a pairs job shows the game that holds the rack", async ({ page, request }) => {
  const suffix = crypto.randomUUID().slice(0, 8);
  const [a, b] = [`e12d-a-${suffix}`, `e12d-b-${suffix}`];
  const players = [await api.createStaticConfig(a, 'equity'), await api.createStaticConfig(b, 'score')];
  const pairsJob = await api.activeJob(
    {
      job_type: 'game_pairs',
      title: `e12d pairs ${suffix}`,
      player_config_ids: players,
      pairs_per_batch: 1,
      max_pairs: 1,
      capture_positions: true
    },
    10
  );
  await waitUntilSettled(request, pairsJob);

  const found = await request.get(`/api/jobs/${pairsJob}/games/random`);
  const { games } = (await found.json()) as { games: { game_index: number; positions: { rack: string }[] }[] };
  const [first, second] = [...games].sort((x, y) => x.game_index - y.game_index);
  const inFirst = new Set(first.positions.map((p) => p.rack));
  // The search shows the newest turn with the rack: one beside a turn of the
  // first game, whose board would otherwise be shown.
  const newest = new Map(second.positions.map((p, turn) => [p.rack, turn]));
  const [rack] = [...newest].find(([r, turn]) => !inFirst.has(r) && turn < first.positions.length)!;

  await page.goto(`/jobs/${pairsJob}`);
  await expect(page.getByTestId('saved-pair')).toBeVisible();
  await page.getByLabel('Rack').fill(rack);
  await page.getByRole('button', { name: 'Search' }).click();
  await expect(page.getByText(`Position 1 with the rack ${rack}`)).toBeVisible();
  await expect(page.getByTestId('position-rack')).toHaveText(rack);
  await expect(page.getByTestId('pair-toggle').nth(1)).toHaveAttribute('aria-pressed', 'true');
});
