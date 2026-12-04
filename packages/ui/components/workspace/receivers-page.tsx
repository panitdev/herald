import { useQuery } from "@tanstack/react-query"
import { useTranslation } from "react-i18next"
import { useAuth } from "@/lib/auth-store"
import { emailReceiversQuery } from "@/lib/queries"
import { Badge } from "@/components/ui/badge"
import { WorkspaceEmpty, WorkspacePage, WorkspaceSection } from "@/components/workspace/page-shell"

export function WorkspaceReceiversPage() {
  const { t } = useTranslation()
  const { user } = useAuth()
  const { data: receivers = [], isPending, isError } = useQuery(emailReceiversQuery(user?.directoryId))
  const scoped = receivers.filter((receiver) => receiver.directoryId === user?.directoryId)
  // A unit serves its directory's single domain, the one in the user's address.
  const domain = user?.address.split("@")[1]
  return (
    <WorkspacePage title={t("workspace.receivers.title")} description={t("workspace.receivers.description")}>
      <WorkspaceSection>
        {isPending || isError || !scoped.length ? <WorkspaceEmpty>{t(isError ? "workspace.common.failed" : isPending ? "workspace.common.loading" : "workspace.receivers.empty")}</WorkspaceEmpty> : (
          <ul className="divide-y divide-border">
            {scoped.map((receiver) => <li key={receiver.id} className="space-y-1 px-4 py-3">
              <div className="flex items-center gap-2 text-sm font-medium">
                {receiver.displayName}
                {receiver.isSystem && <Badge variant="secondary">{t("workspace.common.system")}</Badge>}
                {!receiver.isActive && <Badge variant="outline">{t("workspace.common.inactive")}</Badge>}
              </div>
              <p className="text-xs text-muted-foreground">{domain ?? t("workspace.receivers.noDomain")}</p>
            </li>)}
          </ul>
        )}
      </WorkspaceSection>
      <p className="text-xs text-muted-foreground">{t("workspace.common.needsAdmin")}</p>
    </WorkspacePage>
  )
}
