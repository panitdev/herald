import type { Session } from "@panit/surge-client"
import type { MeResponse } from "@/lib/api"

export type AuthUser = {
  id: string
  address: string
  addresses: string[]
  directoryId: string
  identityId: string
  displayName: string
  avatarUrl: string | null
}

export function profileUser(data: MeResponse, session: Session | null, avatarUrl: string | null): AuthUser {
  const address = session?.address ?? data.address
  return {
    id: data.id,
    address,
    addresses: [address],
    directoryId: session?.directory_id ?? "",
    identityId: session?.identity.id ?? "",
    displayName: data.display_name,
    avatarUrl,
  }
}

export function cachedUserMatchesSession(user: AuthUser, session: Session): boolean {
  return user.identityId === session.identity.id && user.directoryId === session.directory_id
}
