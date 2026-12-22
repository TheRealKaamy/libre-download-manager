# Security

## Reporting a problem

Please don't open a public issue for a security problem. Report it privately
on GitHub instead: open the repository's **Security** tab and choose
**Report a vulnerability**. Say what you found, how to make it happen, and
which version and system you used.

You'll get an answer within a week. Once it is fixed, the release notes say
what was fixed and credit you, unless you'd rather not be named.

## Which versions

Only the latest release gets security fixes. LDM is still early (version 0.x),
so please update before reporting.

## What counts

Anything that lets someone else do something to your computer or your data
through LDM, for example:

- a web page, a server or a file name that makes LDM write outside the folder
  you chose, or overwrite a file it shouldn't
- another program or user on the same computer controlling LDM through its
  local socket or the browser helper (`ldm-nmh`)
- the browser add-on or helper leaking cookies or logins to the wrong site
- LDM trusting a download or a checksum it shouldn't

A download that is slow, fails or resumes wrongly is a normal bug: open an
issue for it.
