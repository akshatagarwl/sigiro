"use client";

import { IconPlugConnected } from "@tabler/icons-react";

import { Button } from "@/components/ui/button";
import {
  Empty,
  EmptyContent,
  EmptyDescription,
  EmptyHeader,
  EmptyMedia,
  EmptyTitle,
} from "@/components/ui/empty";
import { isOpenMode } from "@/lib/sigiro/query";

const HOSTED_GUIDE = "/docs/how-to/hosted-onboarding/";
const LOCAL_GUIDE = "/docs/tutorials/quickstart/";

/**
 * The stock shadcn Empty block, filled with what a first-time reader needs to
 * send data to the server they are looking at. An open-mode server is local or
 * self-hosted, so it shows its own origin and needs no token; the dashboard
 * port also accepts OTLP/HTTP. Otherwise it shows the hosted facts that
 * `www/docs/how-to/hosted-onboarding.md` states; keep them in step with it.
 */
export function SetupEmpty({ range }: { range: string }) {
  if (isOpenMode()) return <LocalSetupEmpty range={range} />;
  return (
    <Empty className="border" data-state="setup" data-mode="hosted">
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <IconPlugConnected />
        </EmptyMedia>
        <EmptyTitle>No telemetry in the {range}</EmptyTitle>
        <EmptyDescription>
          Point any OpenTelemetry SDK at sigiro over OTLP/HTTP. Your service
          shows up here a few seconds after its first export.
        </EmptyDescription>
      </EmptyHeader>
      <HostedContent />
    </Empty>
  );
}

function LocalSetupEmpty({ range }: { range: string }) {
  const origin = window.location.origin;
  return (
    <Empty className="border" data-state="setup" data-mode="local">
      <EmptyHeader>
        <EmptyMedia variant="icon">
          <IconPlugConnected />
        </EmptyMedia>
        <EmptyTitle>No telemetry in the {range}</EmptyTitle>
        <EmptyDescription>
          Point any OpenTelemetry SDK at this server over OTLP/HTTP. Your
          service shows up here a few seconds after its first export.
        </EmptyDescription>
      </EmptyHeader>
      <EmptyContent className="max-w-2xl text-left">
        <pre className="bg-muted w-full overflow-x-auto rounded-md p-3 text-xs">
          {`export OTEL_EXPORTER_OTLP_ENDPOINT="${origin}"
export OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf"
export OTEL_SERVICE_NAME="checkout"`}
        </pre>
        <ul className="text-muted-foreground grid list-disc gap-1 pl-5 text-sm">
          <li>
            The SDK adds <code>/v1/traces</code>, <code>/v1/logs</code> and{" "}
            <code>/v1/metrics</code>. By default this server also takes
            OTLP/HTTP on port <code>4318</code> and gRPC on <code>4317</code>.
          </li>
          <li>
            No token is needed: this server runs in open mode. Unset any{" "}
            <code>OTEL_EXPORTER_OTLP_HEADERS</code> left over from a hosted
            setup.
          </li>
          <li>
            Run <code>sigiro status</code> to check that data is arriving.
          </li>
        </ul>
        <Button asChild>
          <a href={LOCAL_GUIDE}>Open the quickstart</a>
        </Button>
      </EmptyContent>
    </Empty>
  );
}

function HostedContent() {
  return (
    <EmptyContent className="max-w-2xl text-left">
      <pre className="bg-muted w-full overflow-x-auto rounded-md p-3 text-xs">
        {`export OTEL_EXPORTER_OTLP_ENDPOINT="https://sigiro.com"
export OTEL_EXPORTER_OTLP_PROTOCOL="http/protobuf"
export OTEL_EXPORTER_OTLP_HEADERS="Authorization=Bearer $(sigiro auth token)"
export OTEL_SERVICE_NAME="checkout"`}
      </pre>
      <ul className="text-muted-foreground grid list-disc gap-1 pl-5 text-sm">
        <li>
          The endpoint is <code>https://sigiro.com</code> with no port; the SDK
          adds <code>/v1/traces</code>, <code>/v1/logs</code> and{" "}
          <code>/v1/metrics</code>. gRPC is not available, so use HTTP.
        </li>
        <li>
          The token comes from <code>sigiro auth token</code> once the CLI is
          signed in (<code>curl -fsSL https://sigiro.com/install | sh</code>,
          then <code>sigiro auth login</code>). It lasts 15 minutes, which is
          enough to try sigiro.
        </li>
        <li>
          A long-running service sends with an ingest key instead: run{" "}
          <code>sigiro ingest-keys create --name checkout</code> and put the
          printed <code>sigiro_…</code> key where the token is, as{" "}
          <code>Authorization=Bearer sigiro_…</code>. It does not expire, can
          only send telemetry, and is shown once.
        </li>
      </ul>
      <Button asChild>
        <a href={HOSTED_GUIDE}>Open the setup guide</a>
      </Button>
    </EmptyContent>
  );
}
