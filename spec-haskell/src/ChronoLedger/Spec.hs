-- |
-- Module      : ChronoLedger.Spec
-- Description : Pure, executable specification of the ChronoLedger-X ledger.
--
-- This module is the /mathematical oracle/ for every systems-level engine in
-- the monorepo (Rust core, C++ ingestion, Noir circuits). It is deliberately
-- naive and obviously correct; performance is a non-goal.
--
-- = Model
--
-- * Money is a signed 128-bit fixed-point integer in atomic units
--   (1 unit = 10^-8 of the currency). There is no floating point anywhere.
--   Haskell's 'Integer' is used for exact arithmetic, but every value that
--   crosses the API is range-checked to the @i128@ interval.
--
-- * A 'Transaction' is a non-empty list of 'Transfer's (debit account,
--   credit account, strictly positive amount). Because every transfer posts
--   the same magnitude to both sides, the sum of all signed postings is zero
--   /by construction/: an unbalanced transaction is not representable. The
--   only way in from untrusted postings is 'mkTransaction', which validates
--   and decomposes them.
--
-- * Time is bi-temporal. 'ValidTime' is when an event is effective in the
--   real world and may be backdated arbitrarily. 'TransactionTime' is when
--   the ledger recorded it and is non-decreasing. The ledger is append-only:
--   corrections are new entries, never edits.
--
-- * Overflow discipline: for every account, the /gross volume/ (sum of the
--   magnitudes of all its postings) must stay within @i128@. This is a
--   sufficient condition for every point-in-time balance, at every
--   (valid, transaction) cut, to fit in @i128@, and it is order independent
--   to check incrementally.
module ChronoLedger.Spec
  ( -- * Time
    ValidTime (..)
  , TransactionTime (..)
    -- * Identifiers and amounts
  , AccountId (..)
  , i128Max
  , i128Min
  , Amount
  , unAmount
  , mkAmount
  , PosAmount
  , unPosAmount
  , mkPosAmount
    -- * Double entry
  , Side (..)
  , flipSide
  , RawPosting (..)
  , Posting (..)
  , Transfer (..)
  , Transaction
  , TxError (..)
  , txErrorCode
  , mkTransaction
  , transferTx
  , txTransfers
  , txPostings
    -- * Bi-temporal ledger
  , Entry (..)
  , Ledger
  , LedgerError (..)
  , ledgerErrorCode
  , emptyLedger
  , appendTx
  , ledgerEntries
  , ledgerAccounts
  , grossVolume
  , balanceAt
  , trialBalance
  , totalAt
  ) where

import Control.Monad (forM_, when)
import Data.Foldable (toList)
import Data.List.NonEmpty (NonEmpty (..))
import qualified Data.List.NonEmpty as NE
import Data.Map.Strict (Map)
import qualified Data.Map.Strict as Map
import Data.Maybe (listToMaybe)
import Data.Sequence (Seq, ViewR (..), viewr, (|>))
import qualified Data.Sequence as Seq
import Data.Word (Word64)

--------------------------------------------------------------------------------
-- Time

-- | Real-world effective time (nanoseconds, or any monotone unit). May be
-- backdated.
newtype ValidTime = ValidTime Word64
  deriving (Eq, Ord, Show)

-- | Ledger recording time. Non-decreasing across appended entries.
newtype TransactionTime = TransactionTime Word64
  deriving (Eq, Ord, Show)

--------------------------------------------------------------------------------
-- Identifiers and amounts

newtype AccountId = AccountId Word64
  deriving (Eq, Ord, Show)

-- | Largest representable amount: 2^127 - 1.
i128Max :: Integer
i128Max = (2 :: Integer) ^ (127 :: Int) - 1

-- | Smallest representable amount: -2^127.
i128Min :: Integer
i128Min = negate ((2 :: Integer) ^ (127 :: Int))

-- | A signed balance, guaranteed to lie in the @i128@ range.
newtype Amount = Amount Integer
  deriving (Eq, Ord, Show)

unAmount :: Amount -> Integer
unAmount (Amount n) = n

mkAmount :: Integer -> Maybe Amount
mkAmount n
  | n >= i128Min && n <= i128Max = Just (Amount n)
  | otherwise = Nothing

-- | A strictly positive amount in @[1, i128Max]@.
newtype PosAmount = PosAmount Integer
  deriving (Eq, Ord, Show)

unPosAmount :: PosAmount -> Integer
unPosAmount (PosAmount n) = n

mkPosAmount :: Integer -> Maybe PosAmount
mkPosAmount n
  | n >= 1 && n <= i128Max = Just (PosAmount n)
  | otherwise = Nothing

--------------------------------------------------------------------------------
-- Double entry

data Side = Debit | Credit
  deriving (Eq, Ord, Show)

flipSide :: Side -> Side
flipSide Debit = Credit
flipSide Credit = Debit

-- | An untrusted posting as it arrives on the wire. Amounts are arbitrary
-- integers until validated by 'mkTransaction'.
data RawPosting = RawPosting
  { rpAccount :: !AccountId
  , rpSide :: !Side
  , rpAmount :: !Integer
  }
  deriving (Eq, Show)

-- | A validated posting. Debits increase an account's balance, credits
-- decrease it.
data Posting = Posting
  { pAccount :: !AccountId
  , pSide :: !Side
  , pAmount :: !PosAmount
  }
  deriving (Eq, Show)

-- | Atomic unit of double entry: the same positive magnitude is debited from
-- one account and credited to another.
data Transfer = Transfer
  { trDebit :: !AccountId
  , trCredit :: !AccountId
  , trAmount :: !PosAmount
  }
  deriving (Eq, Show)

-- | A balanced, non-empty transaction. The constructor is not exported.
newtype Transaction = Transaction (NonEmpty Transfer)
  deriving (Eq, Show)

data TxError
  = TooFewPostings
  | NonPositiveAmount
  | AmountOutOfRange
  | Unbalanced
  deriving (Eq, Show)

-- | Stable machine-readable codes shared with the JSON test vectors.
txErrorCode :: TxError -> String
txErrorCode TooFewPostings = "too_few_postings"
txErrorCode NonPositiveAmount = "non_positive_amount"
txErrorCode AmountOutOfRange = "amount_out_of_range"
txErrorCode Unbalanced = "unbalanced"

-- | Total constructor from transfers; balanced by construction.
transferTx :: NonEmpty Transfer -> Transaction
transferTx = Transaction

txTransfers :: Transaction -> NonEmpty Transfer
txTransfers (Transaction ts) = ts

-- | The postings of a transaction, debit then credit for each transfer.
txPostings :: Transaction -> [Posting]
txPostings (Transaction ts) = concatMap leg (NE.toList ts)
  where
    leg (Transfer d c a) = [Posting d Debit a, Posting c Credit a]

-- | Validate untrusted postings and decompose them into transfers.
--
-- Checks, in order: at least two postings; every amount positive; every
-- amount within @i128Max@; total debits equal total credits. The
-- decomposition pairs debits and credits greedily in input order, and
-- preserves each account's total debited and total credited magnitude.
mkTransaction :: [RawPosting] -> Either TxError Transaction
mkTransaction rps = do
  when (length rps < 2) (Left TooFewPostings)
  when (any ((<= 0) . rpAmount) rps) (Left NonPositiveAmount)
  when (any ((> i128Max) . rpAmount) rps) (Left AmountOutOfRange)
  let debits = [(a, n) | RawPosting a Debit n <- rps]
      credits = [(a, n) | RawPosting a Credit n <- rps]
  when (sum (map snd debits) /= sum (map snd credits)) (Left Unbalanced)
  case decompose debits credits of
    (t : ts) -> Right (Transaction (t :| ts))
    [] -> Left TooFewPostings -- unreachable: >= 2 positive balanced postings

decompose :: [(AccountId, Integer)] -> [(AccountId, Integer)] -> [Transfer]
decompose ((da, dn) : ds) ((ca, cn) : cs)
  | dn == cn = tr da ca dn : decompose ds cs
  | dn < cn = tr da ca dn : decompose ds ((ca, cn - dn) : cs)
  | otherwise = tr da ca cn : decompose ((da, dn - cn) : ds) cs
  where
    tr d c n = Transfer d c (PosAmount n)
decompose _ _ = []

signedValue :: Posting -> Integer
signedValue (Posting _ Debit n) = unPosAmount n
signedValue (Posting _ Credit n) = negate (unPosAmount n)

--------------------------------------------------------------------------------
-- Bi-temporal ledger

data Entry = Entry
  { entrySeq :: !Word64
  , entryValid :: !ValidTime
  , entryRecorded :: !TransactionTime
  , entryTx :: !Transaction
  }
  deriving (Eq, Show)

data Ledger = Ledger
  { lEntries :: !(Seq Entry)
  , lGross :: !(Map AccountId Integer)
  }
  deriving (Eq, Show)

data LedgerError
  = TxTimeRegression
  | GrossOverflow AccountId
  deriving (Eq, Show)

ledgerErrorCode :: LedgerError -> String
ledgerErrorCode TxTimeRegression = "tx_time_regression"
ledgerErrorCode (GrossOverflow _) = "gross_overflow"

emptyLedger :: Ledger
emptyLedger = Ledger Seq.empty Map.empty

ledgerEntries :: Ledger -> [Entry]
ledgerEntries = toList . lEntries

-- | Every account that has ever been posted to, ascending.
ledgerAccounts :: Ledger -> [AccountId]
ledgerAccounts = Map.keys . lGross

-- | Sum of posting magnitudes for an account over the whole ledger.
grossVolume :: AccountId -> Ledger -> Integer
grossVolume a = Map.findWithDefault 0 a . lGross

lastRecorded :: Ledger -> Maybe TransactionTime
lastRecorded l = case viewr (lEntries l) of
  EmptyR -> Nothing
  _ :> e -> Just (entryRecorded e)

-- | Append a transaction effective at @vt@, recorded at @tt@.
--
-- Rejected when @tt@ precedes the last recorded transaction time, or when it
-- would push any touched account's gross volume past @i128Max@ (the lowest
-- offending account id is reported). A rejected append leaves the ledger
-- unchanged.
appendTx
  :: ValidTime
  -> TransactionTime
  -> Transaction
  -> Ledger
  -> Either LedgerError Ledger
appendTx vt tt tx l = do
  forM_ (lastRecorded l) $ \lastTt ->
    when (tt < lastTt) (Left TxTimeRegression)
  let delta =
        Map.fromListWith
          (+)
          [(pAccount p, unPosAmount (pAmount p)) | p <- txPostings tx]
      gross' = Map.unionWith (+) (lGross l) delta
      overflowing =
        listToMaybe
          [a | (a, g) <- Map.toAscList gross', Map.member a delta, g > i128Max]
  forM_ overflowing $ \a -> Left (GrossOverflow a)
  let e =
        Entry
          { entrySeq = fromIntegral (Seq.length (lEntries l))
          , entryValid = vt
          , entryRecorded = tt
          , entryTx = tx
          }
  Right l {lEntries = lEntries l |> e, lGross = gross'}

-- | An entry is visible at the cut @(vt, tt)@ iff it was effective by @vt@
-- and already recorded by @tt@: "what did the ledger know at @tt@ about the
-- world as of @vt@?"
visible :: ValidTime -> TransactionTime -> Entry -> Bool
visible vt tt e = entryValid e <= vt && entryRecorded e <= tt

-- | Point-in-time balance of one account at the bi-temporal cut.
balanceAt :: AccountId -> ValidTime -> TransactionTime -> Ledger -> Amount
balanceAt acct vt tt l =
  Amount . sum $
    [ signedValue p
    | e <- toList (lEntries l)
    , visible vt tt e
    , p <- txPostings (entryTx e)
    , pAccount p == acct
    ]

-- | Balances of every account ever posted to (zero where nothing is visible).
trialBalance :: ValidTime -> TransactionTime -> Ledger -> Map AccountId Amount
trialBalance vt tt l = Map.map Amount (Map.unionWith const sums zeros)
  where
    sums =
      Map.fromListWith
        (+)
        [ (pAccount p, signedValue p)
        | e <- toList (lEntries l)
        , visible vt tt e
        , p <- txPostings (entryTx e)
        ]
    zeros = Map.map (const 0) (lGross l)

-- | Sum of all balances at a cut. Conservation of money: always zero.
totalAt :: ValidTime -> TransactionTime -> Ledger -> Integer
totalAt vt tt = sum . map unAmount . Map.elems . trialBalance vt tt
