import { useQuery } from "@tanstack/react-query"
import { useTranslation } from "react-i18next"
import { useAuth } from "@/lib/auth-store"
import { emailSendersQuery } from "@/lib/queries"
import { Badge } from "@/components/ui/badge"
import { WorkspaceEmpty, WorkspacePage, WorkspaceSection } from "@/components/workspace/page-shell"

export function WorkspaceSendersPage() {
  const { t } = useTranslation()
  const { user } = useAuth()
  const { data: senders = [], isPending, isError } = useQuery(emailSendersQuery(user?.directoryId))
  const scoped = senders.filter((sender) => sender.directoryId === user?.directoryId)
  // A unit serves its directory's single domain, the one in the user's address.
  const domain = user?.address.split("@")[1]
  return (
    <WorkspacePage title={t("workspace.senders.title")} description={t("workspace.senders.description")}>
      <WorkspaceSection>
        {isPending || isError || !scoped.length ? <WorkspaceEmpty>{t(isError ? "workspace.common.failed" : isPending ? "workspace.common.loading" : "workspace.senders.empty")}</WorkspaceEmpty> : (
          <ul className="divide-y divide-border">
            {scoped.map((sender) => <li key={sender.id} className="space-y-1 px-4 py-3">
              <div className="flex items-center gap-2 text-sm font-medium">
                {sender.displayName}<Badge variant="secondary">{sender.provider}</Badge>
                {sender.isSystem && <Badge variant="secondary">{t("workspace.common.system")}</Badge>}
                {!sender.isActive && <Badge variant="outline">{t("workspace.common.inactive")}</Badge>}
              </div>
              <p className="text-xs text-muted-foreground">{sender.fromAddress ?? domain ?? t("workspace.senders.noDomain")}</p>
            </li>)}
          </ul>
        )}
      </WorkspaceSection>
      <p className="text-xs text-muted-foreground">{t("workspace.common.needsAdmin")}</p>
    </WorkspacePage>
  )
}
