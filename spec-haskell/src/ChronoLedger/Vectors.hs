-- |
-- Module      : ChronoLedger.Vectors
-- Description : Deterministic JSON test-vector generator (spec -> engines).
--
-- Produces @ledger_vectors.json@, consumed by the Rust core and C++ ingestion
-- differential tests. Output is a pure function of the code in this package:
-- randomness comes from a self-contained SplitMix64 PRNG with fixed seeds, so
-- it does not depend on the QuickCheck version. Amounts are emitted as
-- decimal strings because they exceed the exact range of JSON numbers.
module ChronoLedger.Vectors
  ( renderVectors
  , vectorSchemaVersion
  ) where

import Control.Monad (forM, replicateM)
import Data.Bits (shiftR, xor)
import Data.List (intercalate)
import Data.List.NonEmpty (NonEmpty (..))
import qualified Data.List.NonEmpty as NE
import qualified Data.Map.Strict as Map
import Data.Word (Word64)

import ChronoLedger.Spec

vectorSchemaVersion :: Int
vectorSchemaVersion = 1

-- | Stand-in for "infinity" on both time axes in queries.
farFuture :: Word64
farFuture = 1000000

--------------------------------------------------------------------------------
-- Deterministic PRNG (SplitMix64) and a tiny state monad over it

newtype Rng = Rng Word64

nextW :: Rng -> (Word64, Rng)
nextW (Rng s) = (z3, Rng s')
  where
    s' = s + 0x9E3779B97F4A7C15
    z1 = (s' `xor` (s' `shiftR` 30)) * 0xBF58476D1CE4E5B9
    z2 = (z1 `xor` (z1 `shiftR` 27)) * 0x94D049BB133111EB
    z3 = z2 `xor` (z2 `shiftR` 31)

newtype R a = R {runR :: Rng -> (a, Rng)}

instance Functor R where
  fmap f (R g) = R $ \s -> case g s of (a, s') -> (f a, s')

instance Applicative R where
  pure a = R $ \s -> (a, s)
  R f <*> R g = R $ \s -> case f s of
    (h, s1) -> case g s1 of
      (a, s2) -> (h a, s2)

instance Monad R where
  R g >>= f = R $ \s -> case g s of (a, s1) -> runR (f a) s1

rBelow :: Word64 -> R Word64
rBelow n = R $ \s -> case nextW s of (w, s') -> (w `mod` n, s')

rRange :: Word64 -> Word64 -> R Word64
rRange lo hi = (+ lo) <$> rBelow (hi - lo + 1)

rChance :: Word64 -> R Bool
rChance n = (== 0) <$> rBelow n

rPick :: NonEmpty a -> R a
rPick xs = (xs NE.!!) . fromIntegral <$> rBelow (fromIntegral (NE.length xs))

--------------------------------------------------------------------------------
-- Cases

data Op = Op ValidTime TransactionTime [RawPosting]

data Query = Query AccountId ValidTime TransactionTime

op :: Word64 -> Word64 -> [RawPosting] -> Op
op v t = Op (ValidTime v) (TransactionTime t)

dr, cr :: Word64 -> Integer -> RawPosting
dr a = RawPosting (AccountId a) Debit
cr a = RawPosting (AccountId a) Credit

-- | Replay ops through the spec, returning the final ledger and the expected
-- outcome string of every op: @"ok"@ or @"err:<code>"@.
runOps :: [Op] -> (Ledger, [String])
runOps = go emptyLedger []
  where
    go l acc [] = (l, reverse acc)
    go l acc (o : os) = case step l o of
      Left code -> go l (("err:" ++ code) : acc) os
      Right l' -> go l' ("ok" : acc) os
    step l (Op vt tt raw) = case mkTransaction raw of
      Left e -> Left (txErrorCode e)
      Right tx -> either (Left . ledgerErrorCode) Right (appendTx vt tt tx l)

fixedCases :: [(String, [Op])]
fixedCases =
  [ ( "backdated-correction"
    , [ op 10 1 [dr 1 100, cr 2 100]
      , op 3 5 [dr 1 50, cr 3 50]
      , op 3 6 [dr 3 20, cr 1 20]
      ]
    )
  , ( "gross-overflow"
    , [ op 1 1 [dr 1 i128Max, cr 2 i128Max]
      , op 2 2 [dr 1 1, cr 3 1]
      , op 3 3 [dr 3 1, cr 2 1]
      , op 4 4 [dr 4 5, cr 5 5]
      ]
    )
  , ( "tx-time-regression"
    , [ op 1 10 [dr 1 5, cr 2 5]
      , op 2 9 [dr 1 5, cr 2 5]
      , op 3 10 [dr 1 7, cr 2 7]
      ]
    )
  , ( "reversal"
    , [ op 7 1 [dr 1 40, cr 2 25, cr 3 15]
      , op 7 2 [cr 1 40, dr 2 25, dr 3 15]
      ]
    )
  , ( "multi-leg-same-account"
    , [op 1 1 [dr 1 10, cr 1 4, cr 2 6]]
    )
  ]

validationCases :: [(String, [RawPosting])]
validationCases =
  [ ("balanced-two-leg", [dr 1 10, cr 2 10])
  , ("balanced-multi-leg", [dr 1 10, dr 2 5, cr 3 12, cr 4 3])
  , ("balanced-account-on-both-sides", [dr 1 10, cr 1 4, cr 2 6])
  , ("balanced-max-amount", [dr 1 i128Max, cr 2 i128Max])
  , ("empty", [])
  , ("single-posting", [dr 1 10])
  , ("zero-amount", [dr 1 0, cr 2 0])
  , ("negative-amount", [dr 1 (-5), cr 2 (-5)])
  , ("amount-above-i128-max", [dr 1 (i128Max + 1), cr 2 (i128Max + 1)])
  , ("unbalanced", [dr 1 10, cr 2 9])
  , ("all-debits", [dr 1 10, dr 2 10])
  ]

--------------------------------------------------------------------------------
-- Random generation

genAmountV :: R Integer
genAmountV = do
  k <- rBelow 20
  if k < 17
    then (+ 1) . toInteger <$> rBelow 1000000
    else
      if k < 19
        then (\x -> 2 ^ (100 :: Int) * (1 + toInteger x)) <$> rBelow 1048576
        else (\x -> i128Max - toInteger x) <$> rBelow 3

genTransferV :: R (Word64, Word64, Integer)
genTransferV = do
  d <- rRange 1 5
  c <- rRange 1 5
  a <- genAmountV
  pure (d, c, a)

genOpV :: Int -> R Op
genOpV i = do
  vt <- rBelow 101
  regress <- rChance 16
  cnt <- rRange 1 3
  ts <- replicateM (fromIntegral cnt) genTransferV
  corrupt <- rBelow 40
  let tt = if regress then 1 else fromIntegral (i + 1) * 10
      raw =
        concat
          [ [RawPosting (AccountId d) Debit a, RawPosting (AccountId c) Credit a]
          | (d, c, a) <- ts
          ]
      raw' = case (corrupt, raw) of
        (0, RawPosting a s n : rest) -> RawPosting a s (n + 1) : rest
        (1, RawPosting a s _ : rest) -> RawPosting a s 0 : rest
        (2, _ : rest) -> rest
        _ -> raw
  pure (Op (ValidTime vt) (TransactionTime tt) raw')

genOpList :: R [Op]
genOpList = do
  n <- rRange 5 20
  forM [0 .. fromIntegral n - 1] genOpV

genQueries :: [Op] -> R [Query]
genQueries ops = replicateM 12 $ do
  a <- rRange 1 6
  vt <- rPick vts
  tt <- rPick tts
  pure (Query (AccountId a) (ValidTime vt) (TransactionTime tt))
  where
    vts =
      0 :| (farFuture : [v | Op (ValidTime v) _ _ <- ops] ++ [v + 1 | Op (ValidTime v) _ _ <- ops])
    tts =
      0 :| (farFuture : [t | Op _ (TransactionTime t) _ <- ops] ++ [t + 1 | Op _ (TransactionTime t) _ <- ops])

--------------------------------------------------------------------------------
-- JSON rendering (dependency-free, deterministic key order)

jStr :: String -> String
jStr s = "\"" ++ concatMap esc s ++ "\""
  where
    esc '"' = "\\\""
    esc '\\' = "\\\\"
    esc c = [c]

jObj :: [(String, String)] -> String
jObj kvs = "{" ++ intercalate "," [jStr k ++ ":" ++ v | (k, v) <- kvs] ++ "}"

jArr :: [String] -> String
jArr xs = "[" ++ intercalate "," xs ++ "]"

jArrLines :: [String] -> String
jArrLines [] = "[]"
jArrLines xs = "[\n" ++ intercalate ",\n" xs ++ "\n]"

jObjLines :: [(String, String)] -> String
jObjLines kvs =
  "{\n" ++ intercalate ",\n" ["  " ++ jStr k ++ ": " ++ v | (k, v) <- kvs] ++ "\n}\n"

sideName :: Side -> String
sideName Debit = "debit"
sideName Credit = "credit"

renderPosting :: RawPosting -> String
renderPosting (RawPosting (AccountId a) s n) =
  jObj [("account", show a), ("side", jStr (sideName s)), ("amount", jStr (show n))]

renderOp :: Op -> String -> String
renderOp (Op (ValidTime v) (TransactionTime t) raw) expect =
  jObj
    [ ("valid_time", show v)
    , ("tx_time", show t)
    , ("postings", jArr (map renderPosting raw))
    , ("expect", jStr expect)
    ]

renderQuery :: Ledger -> Query -> String
renderQuery l (Query a@(AccountId ai) vt@(ValidTime v) tt@(TransactionTime t)) =
  jObj
    [ ("account", show ai)
    , ("valid_time", show v)
    , ("tx_time", show t)
    , ("balance", jStr (show (unAmount (balanceAt a vt tt l))))
    ]

renderCase :: (String, [Op], [Query]) -> String
renderCase (name, ops, qs) =
  jObj
    [ ("name", jStr name)
    , ("ops", jArrLines (zipWith renderOp ops expects))
    , ("queries", jArrLines (map (renderQuery ledger) qs))
    , ("accepted_entries", show (length (ledgerEntries ledger)))
    , ( "final_trial_balance"
      , jArr
          [ jObj [("account", show a), ("balance", jStr (show (unAmount b)))]
          | (AccountId a, b) <- Map.toAscList (trialBalance (ValidTime farFuture) (TransactionTime farFuture) ledger)
          ]
      )
    ]
  where
    (ledger, expects) = runOps ops

renderValidation :: (String, [RawPosting]) -> String
renderValidation (name, raw) =
  jObj
    [ ("name", jStr name)
    , ("postings", jArr (map renderPosting raw))
    , ("expect", jStr (either (("err:" ++) . txErrorCode) (const "ok") (mkTransaction raw)))
    ]

pad4 :: Int -> String
pad4 i = replicate (4 - length s) '0' ++ s
  where
    s = show i

allCases :: [(String, [Op], [Query])]
allCases = zipWith build [0 :: Word64 ..] (fixedCases ++ randomCases)
  where
    randomCases =
      [ ("random-" ++ pad4 i, fst (runR genOpList (Rng (0xABCDEF0 + fromIntegral i))))
      | i <- [0 .. 63 :: Int]
      ]
    build idx (name, ops) =
      (name, ops, fst (runR (genQueries ops) (Rng (0xC0FFEE + idx))))

-- | The complete vector file, ready to write to disk.
renderVectors :: String
renderVectors =
  jObjLines
    [ ("schema_version", show vectorSchemaVersion)
    , ("scale_digits", "8")
    , ("amount_min", jStr (show i128Min))
    , ("amount_max", jStr (show i128Max))
    , ("far_future", show farFuture)
    , ("tx_validation", jArrLines (map renderValidation validationCases))
    , ("cases", jArrLines (map renderCase allCases))
    ]
