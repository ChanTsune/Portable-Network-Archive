# Candidate normative amendments — not adopted

## POSIX.1e independent recording (P2)

Option A retains the original complete access/default contract. Option B permits independent recording: access count zero means access ACL not recorded; default count 0xffffffff means default ACL not recorded, zero means explicitly absent, and other values encode the stated number of ACEs. Both components unrecorded is invalid. Nonzero access counts below three are invalid. The sentinel cannot collide with a realizable count: even two bytes per ACE would exceed the PNA u32 chunk length. A decoder must not apply an unrecorded component as an empty ACL. Option C uses a separate presence bitmap instead; it is more explicit but changes the layout and adds a field. Recommend B only if independent explicit absence is in scope. No acquisition provenance is encoded.

## NFS and Darwin (N2/N3/D2)

Unknown semantic values with a known layout are not malformed merely because their meaning is unsupported. A decoder must not apply an ACL by silently dropping an unsupported ACE or interpreting an unknown principal as a known one. Opaque preservation is permitted subject to unsafe-to-copy rules. Unknown XDR union discriminants are unsupported layouts, not skippable ACEs. NFSv4.1 presence must be 1, 2 or 3; known ACE types must match their component. Darwin NOACL sentinel has no ACEs; encoders write zero flags and decoders ignore flags in this state.

## Windows (W2/W3)

Recorded component presence describes the representation, not acquisition success. Native ACE bytes and sequence are retained, including unknown types with valid boundaries. Unsupported ACEs must not be silently discarded when claiming faithful restoration. A partial SACL does not assert absence of categories not represented by ACEs. Explicit category clearing is outside the positive-recording contract; if required, it needs independent representation or an explicitly selected whole-component replacement policy. Do not infer completeness from the descriptor. This choice is pending user scope decision.
