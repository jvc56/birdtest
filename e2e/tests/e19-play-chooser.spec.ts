import { test, expect } from '@playwright/test';
import { AdminApi, waitUntilSettled } from '../lib/api';
import { ADMIN_STATE, SEEDED_DATA } from '../lib/env';

test.use({ storageState: ADMIN_STATE });

/**
 * E-19: a PlayChooser player from the form to its games. The form offers only
 * what PlayChooser reads, and holds the player to a movegen budget; a job
 * with one takes MAGPIE 0.3.0 for its floor; and the positions the player
 * moved from show the simulations and inferences it chose to run.
 */
test('E-19: a PlayChooser player is created, given a job and its positions read', async ({ page, request }) => {
  const api = await AdminApi.open();
  const suffix = crypto.randomUUID().slice(0, 8);
  const [chooser, opponent] = [`e19-chooser-${suffix}`, `e19-static-${suffix}`];
  await api.createStaticConfig(opponent, 'equity');

  await page.goto('/admin/player-configs/new');
  await page.getByLabel('Name').fill(chooser);
  await page.getByLabel('Simming Player').check();
  await expect(page.getByTestId('rollout-search')).toBeVisible();
  await page.getByRole('radio', { name: 'PlayChooser' }).check();
  // The search is PlayChooser's to set: none of a simmer's settings are asked.
  await expect(page.getByTestId('rollout-search')).toHaveCount(0);
  for (const gone of ['Plies (-pl)', 'Stopping % (-sc)', 'Uses Inference (-si)', 'Uses Endgame']) {
    await expect(page.getByLabel(gone, { exact: true }), gone).toHaveCount(0);
  }
  await expect(page.getByTestId('data-tables')).toBeVisible();
  // The seeded files, and no wordmap: the server has none of the fixture
  // lexicon's to hash.
  for (const [label, file] of [
    ['Lexicon (-l)', `NWL23 (${SEEDED_DATA},`],
    ['Leaves (-k)', `NWL23 (${SEEDED_DATA},`],
    ['Win % Model (-winpct)', `winpct (${SEEDED_DATA},`]
  ]) {
    const select = page.getByLabel(label, { exact: true });
    await select.selectOption((await select.locator('option', { hasText: file }).getAttribute('value'))!);
  }
  await page.getByRole('button', { name: 'Show advanced options' }).click();
  await page.getByLabel('Wordmap (-w)').uncheck();

  const budget = page.getByLabel('Movegens per Move (-mb)');
  await expect(budget).toHaveAttribute('required', '');
  await budget.fill('200000');
  await page.getByRole('button', { name: 'Create' }).click();
  await expect(page).toHaveURL(/\/admin\/player-configs$/);
  await expect(page.getByRole('row').filter({ hasText: chooser })).toContainText('PlayChooser');

  // The job form raises the floor to the release that has PlayChooser.
  await page.goto('/admin/jobs/new');
  await page.getByLabel('Job Title').fill(`e19 play chooser ${suffix}`);
  await page.getByLabel('Job Type').selectOption({ label: 'Games' });
  for (const [label, file] of [
    ['Letter Distribution', `english_fixture (${SEEDED_DATA},`],
    ['Board', `standard15 (${SEEDED_DATA},`]
  ]) {
    const select = page.getByLabel(label, { exact: true });
    await select.selectOption((await select.locator('option', { hasText: file }).getAttribute('value'))!);
  }
  // And lowers it again without the player: no released build may meet it yet.
  const floor = page.locator('#magpie');
  await expect(floor).toHaveValue(/^\d/);
  const siteFloor = await floor.inputValue();
  expect(siteFloor).not.toBe('0.3.0');
  await page.getByLabel(chooser, { exact: true }).check();
  await expect(floor).toHaveValue('0.3.0');
  await page.getByLabel(chooser, { exact: true }).uncheck();
  await expect(floor).toHaveValue(siteFloor);
  await page.getByLabel(chooser, { exact: true }).check();
  await page.getByLabel(opponent, { exact: true }).check();
  await expect(floor).toHaveValue('0.3.0');
  await page.getByLabel('Games Per Task').fill('2');
  await page.getByLabel('Games To Play').fill('2');
  await page.getByLabel('Position Recorder').check();
  await page.getByRole('button', { name: 'Create job' }).click();
  await expect(page).toHaveURL(/\/admin\/allocation\?new=[0-9a-f-]{36}$/);
  const jobId = new URL(page.url()).searchParams.get('new')!;
  await api.allocate(jobId, 10);
  await waitUntilSettled(request, jobId);

  // Its turns were simulated and the static player's were not, so stepping
  // through a game shows a win percentage on every other one.
  await page.goto(`/jobs/${jobId}`);
  await page.getByRole('button', { name: 'Random game' }).click();
  await expect(page.getByTestId('game-turn')).toHaveText(/^Turn 1 of \d+$/);
  const winPct = page.getByTestId('position-moves').getByRole('columnheader', { name: 'Win %' });
  const next = page.getByTestId('game-steps').getByRole('button', { name: 'Next turn' });
  const simulated: boolean[] = [];
  for (let turn = 1; turn <= 4; turn++) {
    await expect(page.getByTestId('game-turn')).toHaveText(new RegExp(`^Turn ${turn} of`));
    simulated.push((await winPct.count()) > 0);
    await next.click();
  }
  expect(simulated[0]).not.toBe(simulated[1]);
  expect(simulated).toEqual([simulated[0], simulated[1], simulated[0], simulated[1]]);
  await api.dispose();
});
