import { useEffect, useRef, useState, type ReactNode } from "react"
import { PyratiteError, type FlowResult, type RegistrationInfo, type PyratiteClient } from "@pyratite/client"
import {
  AuthController, AuthRoot, AuthStage, AuthForm, AuthError,
  IdentifierInput, IdentifierDisplay, PasswordInput, TotpInput,
  PassphraseInput, MethodButton, RestartButton, useAuth,
} from "@pyratite/auth-react"
import { useTranslation } from "react-i18next"
import { Dialog, DialogContent, DialogHeader, DialogTitle, DialogDescription } from "@charlotte-ui/dialog"
import { Button } from "@charlotte-ui/button"
import { inlineAuthOptions } from "@/lib/inline-auth"
import { AUTH_PASSPHRASE_DOMAINS } from "@/lib/env"

const inputClass = "mt-1 mb-4 flex h-10 w-full rounded-md border border-input bg-background px-3 text-sm focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring"
const methodClass = "text-sm text-muted-foreground underline underline-offset-4 disabled:opacity-50"

export function SignIn({ client, onAuthenticated, mark, dismissible = false }: {
  client: PyratiteClient
  onAuthenticated: (result: FlowResult) => void
  mark?: ReactNode
  dismissible?: boolean
}) {
  const [open, setOpen] = useState(true)
  const [{ controller, registration }] = useState(() => {
    const registration: { current: RegistrationInfo | null } = { current: null }
    const controller = new AuthController({
      client,
      mode: "inline",
      ...inlineAuthOptions(() => registration.current, AUTH_PASSPHRASE_DOMAINS),
    })
    return { controller, registration }
  })
  useEffect(() => {
    // Read outside controller.loadRegistration(), which reports a failure as the
    // flow's error: an unreadable endpoint must only hide Create account.
    client.getRegistration().then((info) => { registration.current = info }, () => {})
  }, [client, registration])
  const { t } = useTranslation()
  return (
    <Dialog open={open} onOpenChange={(next) => { if (dismissible) setOpen(next) }}>
      <DialogContent className="sm:max-w-md" showCloseButton={dismissible}>
        <DialogHeader>
          {mark}
          <DialogTitle>{t("auth.signIn")}</DialogTitle>
          <DialogDescription>{t("auth.description")}</DialogDescription>
        </DialogHeader>
        <AuthRoot controller={controller}>
          <SignInSteps onAuthenticated={onAuthenticated} />
        </AuthRoot>
      </DialogContent>
    </Dialog>
  )
}

function SignInSteps({ onAuthenticated }: { onAuthenticated: (result: FlowResult) => void }) {
  const { t } = useTranslation()
  const { result, busy, stage } = useAuth()
  const completed = useRef<FlowResult | null>(null)
  useEffect(() => {
    if (result && result !== completed.current) {
      completed.current = result
      onAuthenticated(result)
    }
  }, [result, onAuthenticated])

  return (
    <div className="space-y-4">
      <AuthError>{(error) => {
        const code = error instanceof PyratiteError ? error.code : "unexpected_response"
        const errors = t("auth.errors", { returnObjects: true })
        return <p className="text-sm text-destructive">{errors[code as keyof typeof errors] ?? t("auth.errors.unexpected_response")}</p>
      }}</AuthError>
      {busy && <p role="status" className="text-sm text-muted-foreground">{t("auth.working")}</p>}
      <AuthStage stage="identifier">
        <AuthForm>
          <label className="text-sm font-medium">{t("auth.identifier")}<IdentifierInput className={inputClass} autoFocus /></label>
          <Button type="submit" disabled={busy}>{t("auth.continue")}</Button>
        </AuthForm>
      </AuthStage>
      {stage !== "identifier" && <p className="break-all text-sm"><IdentifierDisplay /></p>}
      <AuthStage stage="password">
        <AuthForm>
          <label className="text-sm font-medium">{t("auth.password")}<PasswordInput className={inputClass} autoFocus /></label>
          <Button type="submit" disabled={busy}>{t("auth.signIn")}</Button>
        </AuthForm>
        <div className="mt-4 flex flex-wrap gap-3">
          <MethodButton method="passphrase" className={methodClass}>{t("auth.usePassphrase")}</MethodButton>
          <MethodButton method="recover" className={methodClass}>{t("auth.resetPassword")}</MethodButton>
          <MethodButton method="register" className={methodClass}>{t("auth.createAccount")}</MethodButton>
        </div>
      </AuthStage>
      <AuthStage stage="totp">
        <AuthForm>
          <label className="text-sm font-medium">{t("auth.code")}<TotpInput className={inputClass} autoFocus /></label>
          <Button type="submit" disabled={busy}>{t("auth.verify")}</Button>
        </AuthForm>
      </AuthStage>
      <AuthStage stage="passphrase">
        <AuthForm>
          <label className="text-sm font-medium">{t("auth.passphrase")}<PassphraseInput className={inputClass} autoFocus /></label>
          <Button type="submit" disabled={busy}>{t("auth.signIn")}</Button>
        </AuthForm>
        <MethodButton method="password" className={methodClass}>{t("auth.usePassword")}</MethodButton>
      </AuthStage>
      <AuthStage stage="recover">
        <AuthForm>
          <label className="text-sm font-medium">{t("auth.passphrase")}<PassphraseInput className={inputClass} autoFocus /></label>
          <label className="text-sm font-medium">{t("auth.newPassword")}<PasswordInput className={inputClass} /></label>
          <Button type="submit" disabled={busy}>{t("auth.resetPassword")}</Button>
        </AuthForm>
      </AuthStage>
      <AuthStage stage="register">
        <AuthForm>
          <label className="text-sm font-medium">{t("auth.newPassword")}<PasswordInput className={inputClass} autoFocus /></label>
          <Button type="submit" disabled={busy}>{t("auth.createAccount")}</Button>
        </AuthForm>
        <MethodButton method="password" className={methodClass}>{t("auth.usePassword")}</MethodButton>
      </AuthStage>
      {stage !== "identifier" && stage !== "complete" && <RestartButton className={methodClass}>{t("auth.changeAccount")}</RestartButton>}
    </div>
  )
}
