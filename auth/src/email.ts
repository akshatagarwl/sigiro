import Cloudflare from "cloudflare";

export interface TransactionalEmail {
  from: string;
  to: string;
  subject: string;
  text: string;
}

export const sendCloudflareEmail = async (
  client: Cloudflare,
  accountId: string,
  message: TransactionalEmail
): Promise<void> => {
  let result;
  try {
    result = await client.emailSending.send({
      account_id: accountId,
      from: message.from,
      to: [message.to],
      subject: message.subject,
      text: message.text,
    });
  } catch (error) {
    throw new Error(
      `Cloudflare Email Sending refused the message: ${describeRefusal(error)}`,
      { cause: error }
    );
  }
  if (
    !result.delivered.includes(message.to) &&
    !result.queued.includes(message.to)
  ) {
    throw new Error(`Cloudflare did not accept email for ${message.to}`);
  }
};

/**
 * The SDK's APIError logged as nothing but a stack trace in Workers Logs, so a
 * plan restriction that dropped every sign-in code read as an unexplained
 * failure. Name the status and Cloudflare's error codes instead.
 */
export const describeRefusal = (error: unknown): string => {
  if (!(error instanceof Cloudflare.APIError)) return String(error);
  const codes = (error.errors ?? []).map(
    (entry) => `[${entry.code}] ${entry.message}`
  );
  const detail = codes.length > 0 ? codes.join("; ") : error.message;
  const hint = (error.errors ?? []).some((entry) => entry.code === 10208)
    ? " (the account is on the Workers Free plan, which sends only to verified destination addresses; upgrade to Workers Paid to email anyone)"
    : "";
  return `HTTP ${error.status ?? "?"} ${detail}${hint}`;
};
