# Google Sheets: read cell values

The Google Sheets node calls the official [spreadsheets.values.get API](https://developers.google.com/workspace/sheets/api/reference/rest/v4/spreadsheets.values/get). It does not edit spreadsheets or call any destination other than `https://sheets.googleapis.com`.

1. Obtain a Google OAuth access token outside z8run, scoped to `https://www.googleapis.com/auth/spreadsheets.readonly` and authorized to access the spreadsheet.
2. Store the token in the z8run Vault and enter its reference (for example, `vault:google-sheets-read`) in the node. Canvas saves and imports reject inline token values.
3. Enter the spreadsheet ID and a literal A1 or R1C1 range (for example, `Sheet1!A1:B20`). Fields are fixed, not evaluated from incoming workflow data.
4. Connect **Rows** and **Error** to the next nodes. Rows are returned as `{ range, majorDimension: "ROWS", values }`; `values` is an array of rows and is empty when the API omits it.

Formatted values are the default. Select unformatted values to retain primitive cell types, or formulas to read their text. The node reads up to 1 MiB; use a smaller range if the response exceeds the limit. It does not follow redirects or expose raw Google error messages. Update a manually supplied Vault token when it expires. The optional [Google Connect pilot](../z8run-api/GOOGLE_CONNECT.md) is a separate setup for interactive Start, not for unattended execution. The node does not add service-account setup or writes.


## Read multiple ranges in one request

In **Range**, enter two to eight A1 or R1C1 ranges, one per line, to read
several areas of the same spreadsheet (including different tabs). Do not
insert blank lines between ranges. A single range still returns the original
`{ range, majorDimension, values }` shape. Multiple ranges use Google's
[read-only batchGet](https://developers.google.com/workspace/sheets/api/reference/rest/v4/spreadsheets.values/batchGet)
and return `{ spreadsheetId, valueRanges: [{ range, majorDimension, values }, …] }`
in the same order as requested. Empty returned ranges have `values: []`.
The row orientation, 1 MiB response limit, timeout and credential/mode
restrictions are unchanged. No additional OAuth scope is required. Batch reads
do not write to Sheets or read across multiple spreadsheets.
