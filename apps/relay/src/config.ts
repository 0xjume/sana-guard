import { z } from 'zod';
import {
  MAX_AGENT_FUNDING,
  MIN_AGENT_FUNDING,
  parseNearToYocto,
  yoctoToNearString,
} from './constants.js';

/**
 * Strict decimal integer. Rejects `1e1`, `0x3`, leading zeros, signs, and
 * fractions so `Number()` cannot coerce them into a real cap.
 */
export function parsePositiveInt(raw: string, name: string): number {
  const trimmed = raw.trim();
  if (!/^[1-9]\d*$/.test(trimmed)) {
    throw new Error(`${name} must be a positive decimal integer`);
  }
  const value = Number(trimmed);
  if (!Number.isSafeInteger(value)) {
    throw new Error(`${name} is out of range`);
  }
  return value;
}

const configSchema = z.object({
  relayAccountId: z.string().min(1),
  relayPrivateKey: z.string().regex(/^ed25519:/),
  nearNetwork: z.enum(['testnet', 'mainnet']),
  nearRpcUrl: z.string().url(),
  guardContractId: z.string().min(1),
  databaseUrl: z.string().min(1),
  ownerRateLimitPerHour: z.coerce.number().int().min(1),
  port: z.coerce.number().int().min(1).max(65535),
  nodeEnv: z.enum(['development', 'production', 'test']),
  logLevel: z.enum(['trace', 'debug', 'info', 'warn', 'error']),
  inviteToken: z.string().optional(),
  ownerAllowlist: z.string().optional(),
  corsOrigins: z.string().optional(),
  adminGateEnabled: z
    .string()
    .default('true')
    .transform((v) => v !== 'false' && v !== '0'),
  trustProxy: z
    .string()
    .default('false')
    .transform((v) => v === 'true' || v === '1'),
  trustProxyHops: z.coerce.number().int().min(1).max(10),
  clientIpHeader: z
    .string()
    .optional()
    .transform((v) => v?.trim().toLowerCase() || undefined)
    .refine((v) => v === undefined || /^[a-z0-9-]+$/.test(v), {
      message: 'CLIENT_IP_HEADER must be a simple header name',
    }),
  rateLimitIpv6Prefix: z.coerce.number().int().min(32).max(128),
});

export interface Config extends z.infer<typeof configSchema> {
  relayBalanceFloorYocto: bigint;
  maxAgentGasFundingYocto: bigint;
  globalDailyBudgetYocto: bigint;
  maxDepositPerCallYocto: bigint;
  ownerDailyBudgetYocto: bigint;
  /** When set, CreateVault rechecks owner_vault_count against this cap. */
  maxVaultsPerOwner?: number;
}

/** Default per-owner daily budget is 0.3 of the global daily budget. */
export function defaultOwnerDailyBudgetYocto(globalNear: string): bigint {
  return (parseNearToYocto(globalNear, 'near') * 3n) / 10n;
}

function loadMaxAgentGasFundingYocto(): bigint {
  const raw = process.env.MAX_AGENT_GAS_FUNDING_NEAR ?? '0.5';
  let yocto: bigint;
  try {
    yocto = parseNearToYocto(raw, 'near');
  } catch {
    throw new Error(`MAX_AGENT_GAS_FUNDING_NEAR is not a NEAR amount: ${raw}`);
  }
  if (yocto < MIN_AGENT_FUNDING || yocto > MAX_AGENT_FUNDING) {
    throw new Error(`MAX_AGENT_GAS_FUNDING_NEAR must be between 0.15 and 0.5 NEAR (got ${raw})`);
  }
  return yocto;
}

export function loadConfig(): Config {
  const globalDaily = process.env.GLOBAL_DAILY_BUDGET_NEAR ?? '1.0';
  const parsed = configSchema.parse({
    relayAccountId: process.env.RELAY_ACCOUNT_ID,
    relayPrivateKey: process.env.RELAY_NEAR_PRIVATE_KEY,
    nearNetwork: process.env.NEAR_NETWORK ?? 'testnet',
    nearRpcUrl: process.env.NEAR_RPC_URL ?? 'https://rpc.testnet.near.org',
    guardContractId: process.env.GUARD_CONTRACT_ID ?? 'guard.djume.testnet',
    databaseUrl: process.env.DATABASE_URL ?? 'sqlite:./relay.db',
    ownerRateLimitPerHour: parsePositiveInt(
      process.env.OWNER_RATE_LIMIT_PER_HOUR ?? '30',
      'OWNER_RATE_LIMIT_PER_HOUR'
    ),
    port: parsePositiveInt(process.env.PORT ?? '3000', 'PORT'),
    nodeEnv: process.env.NODE_ENV ?? 'development',
    logLevel: process.env.LOG_LEVEL ?? 'info',
    inviteToken: process.env.INVITE_TOKEN,
    ownerAllowlist: process.env.OWNER_ALLOWLIST,
    corsOrigins: process.env.CORS_ORIGINS,
    adminGateEnabled: process.env.ADMIN_GATE_ENABLED ?? 'true',
    trustProxy: process.env.TRUST_PROXY ?? 'false',
    trustProxyHops: parsePositiveInt(process.env.TRUST_PROXY_HOPS ?? '1', 'TRUST_PROXY_HOPS'),
    clientIpHeader: process.env.CLIENT_IP_HEADER,
    rateLimitIpv6Prefix: parsePositiveInt(
      process.env.RATE_LIMIT_IPV6_PREFIX ?? '64',
      'RATE_LIMIT_IPV6_PREFIX'
    ),
  });

  const globalDailyBudgetYocto = parseNearToYocto(globalDaily, 'near');
  const ownerDaily =
    process.env.OWNER_DAILY_BUDGET_NEAR ??
    yoctoToNearString(defaultOwnerDailyBudgetYocto(globalDaily));

  const maxVaultsRaw = process.env.MAX_VAULTS_PER_OWNER?.trim();
  const maxVaultsPerOwner = maxVaultsRaw
    ? parsePositiveInt(maxVaultsRaw, 'MAX_VAULTS_PER_OWNER')
    : undefined;

  return {
    ...parsed,
    maxVaultsPerOwner,
    relayBalanceFloorYocto: parseNearToYocto(process.env.RELAY_BALANCE_FLOOR_NEAR ?? '0.5', 'near'),
    maxAgentGasFundingYocto: loadMaxAgentGasFundingYocto(),
    globalDailyBudgetYocto,
    maxDepositPerCallYocto: parseNearToYocto(
      process.env.MAX_DEPOSIT_PER_CALL_NEAR ?? '2.0',
      'near'
    ),
    ownerDailyBudgetYocto: parseNearToYocto(ownerDaily, 'near'),
  };
}
