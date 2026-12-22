// The server explains itself which rule an entry breaks, in English
// (`invalid_input`). These are the frequent ones in German, by the server's
// sentence as its source has it: a part in braces stands for what it names,
// `{1}`, `{2}` … for the same in the German sentence.

export const RULES_DE: [sentence: string, german: string][] = [
  // Names of accounts, groups, shares and pools.
  ['the name must not be empty', 'Der Name darf nicht leer sein.'],
  [
    'the name must start with a lowercase letter',
    'Der Name muss mit einem Kleinbuchstaben beginnen.',
  ],
  [
    "the name may only contain lowercase letters, digits, '_' and '-'",
    'Der Name darf nur Kleinbuchstaben, Ziffern, „_“ und „-“ enthalten.',
  ],
  [
    "the name must start with a lowercase letter and contain only lowercase letters, digits, '_' and '-'",
    'Der Name muss mit einem Kleinbuchstaben beginnen und darf nur Kleinbuchstaben, Ziffern, „_“ und „-“ enthalten.',
  ],
  [
    'the name must be at most {max} characters long',
    'Der Name darf höchstens {1} Zeichen lang sein.',
  ],
  ['the name must be 1 to 32 characters long', 'Der Name muss 1 bis 32 Zeichen lang sein.'],
  ['the name {0:?} is reserved for the system', 'Der Name {1} ist für das System reserviert.'],
  ['the name {0:?} is reserved by ZFS', 'Der Name {1} ist für ZFS reserviert.'],
  ['the name {0:?} is reserved', 'Der Name {1} ist reserviert.'],
  ['a pool with this name exists', 'Es gibt schon einen Pool mit diesem Namen.'],
  ['not an e-mail address', 'Das ist keine E-Mail-Adresse.'],
  // The NAS's name.
  ['the name is empty', 'Der Name ist leer.'],
  ['the name has more than {HOST_NAME_MAX} characters', 'Der Name hat mehr als {1} Zeichen.'],
  [
    'the name may hold only letters (a–z), digits and -',
    'Der Name darf nur Buchstaben (a–z), Ziffern und „-“ enthalten.',
  ],
  [
    'the name may neither begin nor end with -',
    'Der Name darf weder mit „-“ beginnen noch damit enden.',
  ],
  ['the name may not be digits only', 'Der Name darf nicht nur aus Ziffern bestehen.'],
  // Passwords and passphrases.
  [
    'the password must be at least {min} characters long',
    'Das Passwort muss mindestens {1} Zeichen lang sein.',
  ],
  [
    'the password must be at most {max} bytes long',
    'Das Passwort darf höchstens {1} Bytes lang sein.',
  ],
  [
    'the password must contain upper and lower case letters',
    'Das Passwort muss Groß- und Kleinbuchstaben enthalten.',
  ],
  ['the password must contain a digit', 'Das Passwort muss eine Ziffer enthalten.'],
  [
    'the password must contain a character that is neither a letter nor a digit',
    'Das Passwort muss ein Zeichen enthalten, das weder Buchstabe noch Ziffer ist.',
  ],
  [
    'the password must not contain the account name',
    'Das Passwort darf den Namen des Kontos nicht enthalten.',
  ],
  [
    'the password must not contain line breaks or control characters',
    'Das Passwort darf keine Zeilenumbrüche oder Steuerzeichen enthalten.',
  ],
  [
    'the password is one of the most commonly used ones',
    'Das Passwort gehört zu den am häufigsten verwendeten.',
  ],
  [
    'the passphrase needs at least {PASSPHRASE_MIN} characters',
    'Die Passphrase muss mindestens {1} Zeichen lang sein.',
  ],
  // Folders and shares.
  ['not a valid path inside a share', 'Das ist kein gültiger Pfad in einer Freigabe.'],
  ['the folder is no folder of a share', 'Der Ordner liegt in keiner Freigabe.'],
  ['a quota is at least 1 GiB', 'Ein Kontingent beträgt mindestens 1 GiB.'],
  [
    'the quota is below what the share holds ({used} bytes)',
    'Das Kontingent ist kleiner als das, was in der Freigabe liegt ({1} Bytes).',
  ],
  [
    'a Time Machine share holds at least 1 GiB',
    'Eine Freigabe für Time Machine fasst mindestens 1 GiB.',
  ],
  [
    'a workgroup is 1 to 15 letters, digits, - or _, not starting with -',
    'Eine Arbeitsgruppe besteht aus 1 bis 15 Buchstaben, Ziffern, „-“ oder „_“ und beginnt nicht mit „-“.',
  ],
  // Addresses.
  [
    '{0:?} is not an IP address or network such as 192.168.1.0/24',
    '{1} ist weder eine IP-Adresse noch ein Netz wie 192.168.1.0/24.',
  ],
  [
    '{0:?} is no IP address, network, host name or pattern such as *.example.com',
    '{1} ist weder IP-Adresse, Netz, Hostname noch ein Muster wie *.example.com.',
  ],
  ['{0} is not a host name or IP address', '{1} ist weder ein Hostname noch eine IP-Adresse.'],
  ["{0} cannot be the NAS's address", '{1} kann nicht die Adresse des NAS sein.'],
  [
    'a static address needs a prefix length from 1 to 32',
    'Eine feste Adresse braucht eine Präfixlänge von 1 bis 32.',
  ],
  [
    "the gateway {0} is not in the address's network, or is the address itself",
    'Das Gateway {1} liegt nicht im Netz der Adresse oder ist die Adresse selbst.',
  ],
  ['{0} cannot be a name server', '{1} kann kein Nameserver sein.'],
  ['at most {MAX_DNS} name servers, each once', 'Höchstens {1} Nameserver, jeder nur einmal.'],
]

const PART = /\{[^}]*\}/

function pattern(sentence: string): RegExp {
  const parts = sentence.split(new RegExp(PART, 'g'))
  return new RegExp(
    `^${parts.map((p) => p.replace(/[.*+?^$()|[\]\\]/g, '\\$&')).join('(.+)')}$`,
    's',
  )
}

let patterns: { matches: RegExp; german: string }[] | null = null

/** The server's sentence about a broken rule in German, if it is a known one. */
export function ruleInGerman(sentence: string): string | null {
  patterns ??= RULES_DE.map(([known, german]) => ({ matches: pattern(known), german }))
  for (const { matches, german } of patterns) {
    const found = matches.exec(sentence)
    if (!found) continue
    return german.replace(/\{(\d)\}/g, (_, n: string) =>
      // Names come in the quotes of the server's language.
      (found[Number(n)] ?? '').replace(/^"(.*)"$/s, '„$1“'),
    )
  }
  return null
}
