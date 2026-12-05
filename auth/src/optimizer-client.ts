export const OPTIMIZER_CLIENT_ID =
  "https://sigiro.com/api/auth/optimizer-client.json";

let optimizerClientTenantId: string | undefined;
export const configureOptimizerClientTenant = (
  tenantId: string | undefined
): void => {
  optimizerClientTenantId = tenantId === "" ? undefined : tenantId;
};
export const optimizerClientTenant = (): string | undefined =>
  optimizerClientTenantId;
export const OPTIMIZER_CLIENT_METADATA = {
  client_id: OPTIMIZER_CLIENT_ID,
  client_name: "Sigiro Optimizer operator",
  client_uri: "https://sigiro.com/",
  application_type: "native",
  redirect_uris: ["com.sigiro.cli:/oauth/callback"],
  grant_types: [
    "urn:ietf:params:oauth:grant-type:device_code",
    "refresh_token",
  ],
  token_endpoint_auth_method: "none",
  scope:
    "openid profile offline_access tenant:admin optimizer:write query:read",
} as const;
export const OPTIMIZER_CLIENT_METADATA_JSON = JSON.stringify(
  OPTIMIZER_CLIENT_METADATA
);
