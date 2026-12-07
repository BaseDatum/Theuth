// Task-cost fixtures shared by the tests and `dev/tasks-list-fixture.tsx`. The numbers are stated, not computed, so a
// test reads as the sum it asserts: the rolled-up cost of three checkout sessions, a flagged task and a 2x task.
import type { Task } from '@/rpc/bindings/method.roster.output'
import type { TaskCostFlag, TaskCostRollup } from './cost'

/** What each of the three sessions did; the rollup below is their sum. */
export const THREE_SESSIONS = [
  { calls: 5, input_tokens: 60_000, output_tokens: 12_000 },
  { calls: 9, input_tokens: 70_000, output_tokens: 15_000 },
  { calls: 3, input_tokens: 20_000, output_tokens: 5_000 },
] as const

/** calls 5+9+3, input 60k+70k+20k, output 12k+15k+5k = 182k tokens in all; two children across the three sessions. */
export const THREE_SESSION_COST: TaskCostRollup = { calls: 17, input_tokens: 150_000, output_tokens: 32_000, children: 2, sessions: 3 }

/** 540k tokens, 7.2x the owner's median done task (75k). */
export const FLAGGED_COST: TaskCostRollup = { calls: 31, input_tokens: 480_000, output_tokens: 60_000, children: 1, sessions: 2 }
export const FLAG_7_2: TaskCostFlag = { ratio: 7.2, median: 75_000, basis: 'tokens' }

/** The pacer incident shape: many calls, flagged on calls. */
export const FLAG_5_2_CALLS: TaskCostFlag = { ratio: 5.2, median: 5, basis: 'calls' }

/** 2x the median: has a cost, the engine set no flag. */
export const TWO_X_COST: TaskCostRollup = { calls: 12, input_tokens: 120_000, output_tokens: 30_000, children: 0, sessions: 1 }

/** Far past any threshold, but the engine sent no `cost_flag`: the UI must not decide on its own. */
export const HUGE_COST: TaskCostRollup = { calls: 4_000, input_tokens: 90_000_000, output_tokens: 9_000_000, children: 40, sessions: 12 }

/** The generated `Task` has no `cost` fields until the engine half lands; the wire carries them as extra properties. */
export const costed = (t: Task, cost: TaskCostRollup | null, cost_flag?: TaskCostFlag | null): Task => ({ ...t, cost, ...(cost_flag === undefined ? {} : { cost_flag }) }) as Task
