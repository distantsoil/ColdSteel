# Windows code signing

Release tags sign `coldsteel.exe`, its uninstaller and its installer with Azure
Artifact Signing. Until the settings below exist, releases are published
unsigned with a warning. Once `ARTIFACT_SIGNING_PROFILE` is set, a signing
problem stops the release.

Every push runs the same steps with a throwaway certificate, so they are tested
without using the signing quota. A release uses three signatures.

## Set up

An existing signing account and certificate profile can be shared between
projects. The certificate names the publisher, not the app.

1. **Azure**: open the app registration that already signs with the profile, then
   **Certificates & secrets > Federated credentials > Add credential**. Choose
   **Other issuer** and enter:

   | Field | Value |
   |---|---|
   | Issuer | `https://token.actions.githubusercontent.com` |
   | Subject | `repo:distantsoil@9598217/ColdSteel@1505120424:environment:release` |
   | Audience | `api://AzureADTokenExchange` |

   GitHub puts these ID numbers in the subject of repositories created after
   July 15, 2026. The older form without them will not match.

2. **GitHub**: in this repository, create the environment `release` and limit its
   deployments to tags matching `v*`.

3. **GitHub**: add these under **Settings > Secrets and variables > Actions**.
   The variables must be repository variables. The secrets can belong to the
   repository or to the `release` environment.

   | Name | Kind |
   |---|---|
   | `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_SUBSCRIPTION_ID` | secret |
   | `ARTIFACT_SIGNING_ENDPOINT` | variable |
   | `ARTIFACT_SIGNING_ACCOUNT` | variable |
   | `ARTIFACT_SIGNING_PROFILE` | variable |
   | `ARTIFACT_SIGNING_PUBLISHER` | variable: the name on the certificate, exactly |

The app registration needs the role **Artifact Signing Certificate Profile
Signer** on the profile. No password or certificate file is stored on GitHub.
