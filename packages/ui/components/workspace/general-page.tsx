import { useTranslation } from "react-i18next"
import { useAuth } from "@/lib/auth-store"
import { WorkspacePage, WorkspaceSection } from "@/components/workspace/page-shell"

export function WorkspaceGeneralPage() {
  const { user } = useAuth()
  const { t } = useTranslation()
  return (
    <WorkspacePage title={t("workspace.general.title")}>
      <WorkspaceSection>
        <dl className="space-y-4 p-4 text-sm">
          <div><dt className="text-muted-foreground">{t("settings.account.emailAddress")}</dt><dd className="break-all">{user?.address}</dd></div>
          <div><dt className="text-muted-foreground">{t("settings.account.directory")}</dt><dd className="break-all">{user?.directoryId}</dd></div>
        </dl>
        <p className="px-4 pb-4 text-sm text-muted-foreground">{t("workspace.common.needsAdmin")}</p>
      </WorkspaceSection>
    </WorkspacePage>
  )
}
